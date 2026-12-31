#!/usr/bin/env node
// 校验前端 `invoke` 命令在 Web 端（RPC dispatch / 特殊处理 / 浏览器 override）都有落点。
//
// 用法:
//   node scripts/web-parity.mjs [--strict] [--json] [--root <dir>] [--self-test]
//
// 范围与限制:
//   - 前端：扫描 src/**/*.{ts,tsx,js,jsx,mjs}（含 src/web/**）里真正的 invoke(...) 调用，
//     跳过 import/声明/注释/字符串；支持嵌套泛型参数、多行调用、字符串/模板字面量；
//     模板字面量（如 `get_${app}_current_state`）按同文件参数类型 AppIdWith<"domain"> 与
//     src/config/appSpecs.ts 中 `<domain>: true` 的 app 列表展开；无法解析的动态调用记入
//     unresolved，--strict 下同样失败。
//   - RPC 落点：只取 src-tauri/src/web/rpc.rs 的 dispatch() 顶层 match 分支（词法级解析，
//     不会混入嵌套 match 的字符串臂），加上 src-tauri/src/web/server.rs 里显式特殊处理的命令
//     （rpc_handler 的 body.cmd == "..." 与 rpc_stream 唯一接受的 body.cmd != "..."）。
//   - 浏览器 override：src/web/shims/overrides.ts 的 case "..." 标签。
//   - 本脚本只验证“命令名有落点”，不校验入参/返回/流式/错误语义；语义等价必须由 Stage 1 的
//     黑盒 HTTP 契约测试保证，不能把本脚本的输出当作契约等价证明。
import { readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const FRONTEND_EXTS = new Set([".ts", ".tsx", ".js", ".jsx", ".mjs"]);

function walk(dir) {
  const entries = [];
  for (const name of readdirSync(dir)) {
    const full = path.join(dir, name);
    const stat = statSync(full);
    if (stat.isDirectory()) entries.push(...walk(full));
    else entries.push(full);
  }
  return entries;
}

function isIdentChar(ch) {
  return /[A-Za-z0-9_$]/.test(ch);
}
function isIdentStart(ch) {
  return /[A-Za-z_$]/.test(ch);
}

function skipQuoted(text, i, quote) {
  let j = i + 1;
  while (j < text.length) {
    if (text[j] === "\\") {
      j += 2;
      continue;
    }
    if (text[j] === quote) return j + 1;
    j++;
  }
  return j;
}

// 从 open 位置的括号开始跳到对应闭括号之后（跳过字符串/模板/注释）。
function skipBalancedJs(text, i, open, close) {
  let depth = 0;
  let j = i;
  while (j < text.length) {
    const c = text[j];
    if (c === "/" && text[j + 1] === "/") {
      const k = text.indexOf("\n", j);
      j = k < 0 ? text.length : k;
      continue;
    }
    if (c === "/" && text[j + 1] === "*") {
      const k = text.indexOf("*/", j + 2);
      j = k < 0 ? text.length : k + 2;
      continue;
    }
    if (c === '"' || c === "'") {
      j = skipQuoted(text, j, c);
      continue;
    }
    if (c === "`") {
      j = skipTemplate(text, j);
      continue;
    }
    if (c === open) depth++;
    else if (c === close) {
      depth--;
      if (depth === 0) return j + 1;
    }
    j++;
  }
  return text.length;
}

function skipTemplate(text, i) {
  let j = i + 1;
  while (j < text.length) {
    if (text[j] === "\\") {
      j += 2;
      continue;
    }
    if (text[j] === "`") return j + 1;
    if (text[j] === "$" && text[j + 1] === "{") {
      j = skipBalancedJs(text, j + 1, "{", "}");
      continue;
    }
    j++;
  }
  return j;
}

function skipTypeArgs(text, i) {
  // text[i] === "<"，返回匹配的 ">" 之后的位置；处理嵌套泛型与箭头函数类型里的 "=>"。
  let depth = 0;
  let j = i;
  while (j < text.length) {
    const c = text[j];
    if (c === '"' || c === "'") {
      j = skipQuoted(text, j, c);
      continue;
    }
    if (c === "`") {
      j = skipTemplate(text, j);
      continue;
    }
    if (c === "=" && text[j + 1] === ">") {
      j += 2;
      continue;
    }
    if (c === "<") depth++;
    else if (c === ">") {
      depth--;
      if (depth === 0) return j + 1;
    }
    j++;
  }
  return -1;
}

function splitJsArgs(text, start, end) {
  const args = [];
  let paren = 0;
  let bracket = 0;
  let brace = 0;
  let argStart = start;
  let j = start;
  while (j < end) {
    const c = text[j];
    if (c === '"' || c === "'") {
      j = skipQuoted(text, j, c);
      continue;
    }
    if (c === "`") {
      j = skipTemplate(text, j);
      continue;
    }
    if (c === "/" && text[j + 1] === "/") {
      const k = text.indexOf("\n", j);
      j = k < 0 ? end : k;
      continue;
    }
    if (c === "/" && text[j + 1] === "*") {
      const k = text.indexOf("*/", j + 2);
      j = k < 0 ? end : k + 2;
      continue;
    }
    if (c === "(") paren++;
    else if (c === ")") paren--;
    else if (c === "[") bracket++;
    else if (c === "]") bracket--;
    else if (c === "{") brace++;
    else if (c === "}") brace--;
    else if (c === "," && paren === 0 && bracket === 0 && brace === 0) {
      args.push(text.slice(argStart, j).trim());
      argStart = j + 1;
    }
    j++;
  }
  const last = text.slice(argStart, end).trim();
  if (last !== "" || args.length > 0) args.push(last);
  return args;
}

function classifyCommandArg(rawArg) {
  const raw = (rawArg ?? "").trim();
  if (/^["'][A-Za-z0-9_]+["']$/.test(raw)) return { kind: "static", name: raw.slice(1, -1), raw };
  if (/^`[A-Za-z0-9_]+`$/.test(raw)) return { kind: "static", name: raw.slice(1, -1), raw };
  if (raw.startsWith("`") && raw.endsWith("`") && raw.length >= 2) {
    const inner = raw.slice(1, -1);
    const placeholders = [];
    for (const m of inner.matchAll(/\$\{([^}]*)\}/g)) {
      const ident = m[1].trim();
      if (!/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(ident)) return { kind: "unresolved", raw, reason: "模板插值不是简单标识符" };
      placeholders.push(ident);
    }
    if (placeholders.length > 0) return { kind: "template", raw, placeholders: [...new Set(placeholders)] };
    return { kind: "unresolved", raw, reason: "模板字面量命令名不是合法标识符" };
  }
  return { kind: "unresolved", raw, reason: "命令名不是字面量" };
}

function tryParseInvoke(text, wordStart, wordEnd, line) {
  // 只跳过真正的声明位置：import 语句、export { ... } 列表、函数/变量定义名。
  // 不跳过 `export const run = () => invoke("x")` 或 `export function run() { return invoke("x"); }` 里的调用。
  const lineStart = text.lastIndexOf("\n", wordStart - 1) + 1;
  const linePrefix = text.slice(lineStart, wordStart);
  if (/^\s*import\b/.test(linePrefix)) return null;
  if (/^\s*export\s*\{[^}]*$/.test(linePrefix)) return null;
  if (/\bfunction\s+$/.test(linePrefix)) return null;
  if (/\b(?:const|let|var)\s+$/.test(linePrefix)) return null;

  const n = text.length;
  let i = wordEnd;
  while (i < n && /\s/.test(text[i])) i++;
  if (text[i] === "<") {
    i = skipTypeArgs(text, i);
    if (i < 0) return null;
    while (i < n && /\s/.test(text[i])) i++;
  }
  if (text[i] !== "(") return null;
  const close = skipBalancedJs(text, i, "(", ")");
  const args = splitJsArgs(text, i + 1, close - 1);
  const classified = classifyCommandArg(args[0]);
  return { ...classified, line, end: close };
}

function scanInvokeCalls(text) {
  const calls = [];
  const n = text.length;
  let i = 0;
  let line = 1;
  const advance = (to) => {
    for (let k = i; k < to && k < n; k++) if (text[k] === "\n") line++;
    i = to;
  };
  while (i < n) {
    const c = text[i];
    if (c === "/" && text[i + 1] === "/") {
      const k = text.indexOf("\n", i);
      advance(k < 0 ? n : k);
      continue;
    }
    if (c === "/" && text[i + 1] === "*") {
      const k = text.indexOf("*/", i + 2);
      advance(k < 0 ? n : k + 2);
      continue;
    }
    if (c === '"' || c === "'") {
      advance(skipQuoted(text, i, c));
      continue;
    }
    if (c === "`") {
      advance(skipTemplate(text, i));
      continue;
    }
    if (isIdentStart(c)) {
      let j = i + 1;
      while (j < n && isIdentChar(text[j])) j++;
      if (text.slice(i, j) === "invoke") {
        const prev = i > 0 ? text[i - 1] : "";
        if (!(isIdentChar(prev) || prev === ".")) {
          const parsed = tryParseInvoke(text, i, j, line);
          if (parsed) {
            calls.push(parsed);
            advance(parsed.end);
            continue;
          }
        }
      }
      advance(j);
      continue;
    }
    advance(i + 1);
  }
  return calls;
}

// 从 appSpecs.ts 提取各布尔 domain 的 app 列表，例如 piFamily -> [pi, omp, stepcode]。
function parseAppSpecDomains(text) {
  const domains = {};
  const lines = text.split(/\r?\n/);
  let currentApp = null;
  let block = [];
  for (const line of lines) {
    const start = line.match(/^  (?:"([^"]+)"|([A-Za-z0-9_-]+)):\s*\{\s*$/);
    if (start) {
      currentApp = start[1] || start[2];
      block = [];
      continue;
    }
    if (currentApp === null) continue;
    if (/^  \},?\s*$/.test(line)) {
      for (const b of block) {
        const p = b.match(/^\s*([A-Za-z0-9_]+):\s*true,?\s*$/);
        if (p) (domains[p[1]] ??= []).push(currentApp);
      }
      currentApp = null;
      block = [];
    } else {
      block.push(line);
    }
  }
  return domains;
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function expandTemplate(call, fileText, domains) {
  const domainApps = {};
  for (const ph of call.placeholders) {
    const re = new RegExp(`\\b${escapeRegExp(ph)}\\s*:\\s*AppIdWith<"([A-Za-z0-9_]+)">`);
    const m = fileText.match(re);
    if (!m) return { ok: false, reason: `同文件内找不到 ${ph}: AppIdWith<"..."> 参数类型` };
    const apps = domains[m[1]];
    if (!apps || apps.length === 0) return { ok: false, reason: `appSpecs.ts 中没有 ${m[1]}: true 的 app` };
    domainApps[ph] = apps;
  }
  let names = [call.raw.slice(1, -1)];
  for (const ph of call.placeholders) {
    const next = [];
    for (const base of names) {
      for (const app of domainApps[ph]) {
        next.push(base.replace(new RegExp(`\\$\\{\\s*${escapeRegExp(ph)}\\s*\\}`, "g"), app));
      }
    }
    names = next;
  }
  if (names.length === 0 || names.some((name) => !/^[A-Za-z0-9_]+$/.test(name))) {
    return { ok: false, reason: "模板展开结果不是合法命令名" };
  }
  return { ok: true, names: [...new Set(names)] };
}

function skipRustNoise(text, i) {
  const n = text.length;
  while (i < n) {
    const c = text[i];
    if (c === " " || c === "\t" || c === "\r" || c === "\n") {
      i++;
      continue;
    }
    if (c === "/" && text[i + 1] === "/") {
      const k = text.indexOf("\n", i);
      i = k < 0 ? n : k + 1;
      continue;
    }
    if (c === "/" && text[i + 1] === "*") {
      const k = text.indexOf("*/", i + 2);
      i = k < 0 ? n : k + 2;
      continue;
    }
    break;
  }
  return i;
}

function skipRustString(text, i) {
  let j = i + 1;
  while (j < text.length) {
    if (text[j] === "\\") {
      j += 2;
      continue;
    }
    if (text[j] === '"') return j + 1;
    j++;
  }
  return text.length;
}

function trySkipRustRawString(text, i) {
  let j = i;
  if (text[j] === "b") j++;
  if (text[j] !== "r") return -1;
  j++;
  let hashes = 0;
  while (text[j] === "#") {
    hashes++;
    j++;
  }
  if (text[j] !== '"') return -1;
  const endMark = '"' + "#".repeat(hashes);
  const k = text.indexOf(endMark, j + 1);
  return k < 0 ? text.length : k + endMark.length;
}

function trySkipRustChar(text, i) {
  const m = /^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^'\\])'/.exec(text.slice(i, i + 16));
  return m ? i + m[0].length : -1;
}

// text[openIdx] === "{"，返回匹配 "}" 之后的位置。
function skipRustBlock(text, openIdx) {
  const n = text.length;
  let depth = 0;
  let j = openIdx;
  while (j < n) {
    const c = text[j];
    if (c === "/" && text[j + 1] === "/") {
      const k = text.indexOf("\n", j);
      j = k < 0 ? n : k + 1;
      continue;
    }
    if (c === "/" && text[j + 1] === "*") {
      const k = text.indexOf("*/", j + 2);
      j = k < 0 ? n : k + 2;
      continue;
    }
    const rawEnd = trySkipRustRawString(text, j);
    if (rawEnd >= 0) {
      j = rawEnd;
      continue;
    }
    if (c === '"') {
      j = skipRustString(text, j);
      continue;
    }
    if (c === "'") {
      const e = trySkipRustChar(text, j);
      if (e >= 0) {
        j = e;
        continue;
      }
      j++;
      continue;
    }
    if (c === "{") depth++;
    else if (c === "}") {
      depth--;
      if (depth === 0) return j + 1;
    }
    j++;
  }
  return n;
}

function findFnBlock(text, name) {
  const re = new RegExp(`(?:pub\\s+)?(?:async\\s+)?fn\\s+${name}\\b`);
  const m = re.exec(text);
  if (!m) return null;
  const brace = text.indexOf("{", m.index + m[0].length);
  if (brace < 0) return null;
  return { bodyStart: brace + 1, bodyEnd: skipRustBlock(text, brace) - 1 };
}

// 只取 dispatch() 里 `match command { ... }` 的顶层分支，忽略嵌套 match 的字符串分支。
function parseDispatchCommands(rpcText) {
  const fn = findFnBlock(rpcText, "dispatch");
  if (!fn) throw new Error("rpc.rs 中找不到 dispatch()");
  const body = rpcText.slice(fn.bodyStart, fn.bodyEnd);
  const m = /match\s+command\s*\{/.exec(body);
  if (!m) throw new Error("dispatch() 中找不到 `match command {`");
  const text = rpcText;
  const n = text.length;
  let i = skipRustNoise(text, fn.bodyStart + m.index + m[0].length);
  const commands = new Set();
  let arms = 0;
  let nonStringArms = 0;

  const skipArmBody = (start) => {
    let j = skipRustNoise(text, start);
    if (text[j] === "{") {
      const end = skipRustBlock(text, j);
      const k = skipRustNoise(text, end);
      if (text[k] === ",") return k + 1;
      if (text[k] === "}") return k;
      // 只有 `.` / `?` 后缀才视为同一表达式（如 { ... }.await）；
      // 其它情况是省略逗号的下一个分支（Rust 允许块分支后不写逗号）。
      if (text[k] !== "." && text[k] !== "?") return k;
      j = k;
    }
    let depth = 0;
    while (j < n) {
      const c = text[j];
      if (c === "/" && text[j + 1] === "/") {
        const q = text.indexOf("\n", j);
        j = q < 0 ? n : q + 1;
        continue;
      }
      if (c === "/" && text[j + 1] === "*") {
        const q = text.indexOf("*/", j + 2);
        j = q < 0 ? n : q + 2;
        continue;
      }
      const rawEnd = trySkipRustRawString(text, j);
      if (rawEnd >= 0) {
        j = rawEnd;
        continue;
      }
      if (c === '"') {
        j = skipRustString(text, j);
        continue;
      }
      if (c === "'") {
        const e = trySkipRustChar(text, j);
        if (e >= 0) {
          j = e;
          continue;
        }
        j++;
        continue;
      }
      if (c === "{" || c === "(" || c === "[") {
        depth++;
        j++;
        continue;
      }
      if (c === "}" || c === ")" || c === "]") {
        if (depth === 0 && c === "}") return j;
        depth--;
        j++;
        continue;
      }
      if (c === "," && depth === 0) return j + 1;
      j++;
    }
    return j;
  };

  for (;;) {
    i = skipRustNoise(text, i);
    if (i >= n) throw new Error("dispatch() match 解析失败：未遇到结束的 `}`");
    if (text[i] === "}") break;
    const patStart = i;
    let j = i;
    while (j < n) {
      const c = text[j];
      if (c === "/" && text[j + 1] === "/") {
        const q = text.indexOf("\n", j);
        j = q < 0 ? n : q + 1;
        continue;
      }
      if (c === "/" && text[j + 1] === "*") {
        const q = text.indexOf("*/", j + 2);
        j = q < 0 ? n : q + 2;
        continue;
      }
      const rawEnd = trySkipRustRawString(text, j);
      if (rawEnd >= 0) {
        j = rawEnd;
        continue;
      }
      if (c === '"') {
        j = skipRustString(text, j);
        continue;
      }
      if (c === "'") {
        const e = trySkipRustChar(text, j);
        if (e >= 0) {
          j = e;
          continue;
        }
        j++;
        continue;
      }
      if (c === "=" && text[j + 1] === ">") break;
      j++;
    }
    if (j >= n) throw new Error("dispatch() match 解析失败：分支缺少 `=>`");
    const pattern = text.slice(patStart, j).trim();
    const beforeGuard = pattern.split(/\sif\s/)[0];
    const names = [...beforeGuard.matchAll(/"([A-Za-z0-9_]+)"/g)].map((x) => x[1]);
    arms++;
    if (names.length === 0) nonStringArms++;
    for (const name of names) commands.add(name);
    i = skipArmBody(j + 2);
  }
  if (commands.size === 0) throw new Error("dispatch() 未解析出任何命令分支");
  return { commands, arms, nonStringArms };
}

// server.rs 中不经 dispatch() 的显式特殊处理命令：
//   rpc_handler: body.cmd == "..." -> 专用处理函数
//   rpc_stream:  仅接受 body.cmd != "..." 的那一条流式命令
function parseSpecialCommands(serverText) {
  const special = new Set();
  const handler = findFnBlock(serverText, "rpc_handler");
  if (handler) {
    const body = serverText.slice(handler.bodyStart, handler.bodyEnd);
    for (const m of body.matchAll(/body\.cmd\s*==\s*"([A-Za-z0-9_]+)"/g)) special.add(m[1]);
  }
  const stream = findFnBlock(serverText, "rpc_stream");
  if (stream) {
    const body = serverText.slice(stream.bodyStart, stream.bodyEnd);
    for (const m of body.matchAll(/body\.cmd\s*!=\s*"([A-Za-z0-9_]+)"/g)) special.add(m[1]);
  }
  return special;
}

function parseOverrides(text) {
  const overrides = new Set();
  for (const m of text.matchAll(/case\s+"([A-Za-z0-9_]+)":/g)) overrides.add(m[1]);
  return overrides;
}

function addSource(map, name, source) {
  let list = map.get(name);
  if (!list) {
    list = [];
    map.set(name, list);
  }
  if (!list.includes(source)) list.push(source);
}

function analyze(root) {
  const srcDir = path.join(root, "src");
  const appSpecsPath = path.join(srcDir, "config", "appSpecs.ts");
  const appSpecsText = readFileSync(appSpecsPath, "utf8");
  const domains = parseAppSpecDomains(appSpecsText);

  const staticCmds = new Map();
  const expandedCmds = new Map();
  const unresolved = [];
  let callsites = 0;
  for (const file of walk(srcDir)) {
    if (!FRONTEND_EXTS.has(path.extname(file))) continue;
    const rel = path.relative(root, file).split(path.sep).join("/");
    const text = readFileSync(file, "utf8");
    for (const call of scanInvokeCalls(text)) {
      callsites++;
      const where = `${rel}:${call.line}`;
      if (call.kind === "static") {
        addSource(staticCmds, call.name, where);
      } else if (call.kind === "template") {
        const expanded = expandTemplate(call, text, domains);
        if (!expanded.ok) {
          unresolved.push({ where, raw: call.raw, reason: expanded.reason });
        } else {
          for (const name of expanded.names) addSource(expandedCmds, name, `${where} (模板 ${call.raw})`);
        }
      } else {
        unresolved.push({ where, raw: call.raw, reason: call.reason });
      }
    }
  }

  const rpcText = readFileSync(path.join(root, "src-tauri", "src", "web", "rpc.rs"), "utf8");
  const serverText = readFileSync(path.join(root, "src-tauri", "src", "web", "server.rs"), "utf8");
  const dispatch = parseDispatchCommands(rpcText);
  const special = parseSpecialCommands(serverText);
  const rpcAll = new Set([...dispatch.commands, ...special]);

  const overrideText = readFileSync(path.join(srcDir, "web", "shims", "overrides.ts"), "utf8");
  const overrides = parseOverrides(overrideText);

  const allFrontend = new Map();
  for (const [name, sources] of staticCmds) for (const s of sources) addSource(allFrontend, name, s);
  for (const [name, sources] of expandedCmds) for (const s of sources) addSource(allFrontend, name, s);

  const missing = [...allFrontend.keys()].filter((name) => !rpcAll.has(name) && !overrides.has(name)).sort();

  return {
    callsites,
    frontend: { commands: allFrontend, staticCount: staticCmds.size, expandedCount: expandedCmds.size },
    rpc: { dispatch: dispatch.commands, dispatchArms: dispatch.arms, special, all: rpcAll },
    overrides,
    missing,
    unresolved,
  };
}

function runSelfTest() {
  let pass = 0;
  let fail = 0;
  const check = (label, cond) => {
    if (cond) {
      pass++;
      console.log(`selftest PASS: ${label}`);
    } else {
      fail++;
      console.error(`selftest FAIL: ${label}`);
    }
  };

  const sample = `
import { invoke } from "@tauri-apps/api/core";
// invoke("commented_out")
/* invoke("block_commented") */
const s = "invoke('in_string')";
export async function call() {
  await invoke("alpha");
  await invoke<Record<string, () => void>>("beta", { nested: { a: (x: number) => x } });
  await invoke(
    "gamma",
    {},
  );
  await invoke(\`delta\`);
  await invoke(\`get_\${app}_current_state\`, { app });
  await someObj.invoke("not_tauri");
}
`;
  const calls = scanInvokeCalls(sample);
  const staticNames = calls.filter((c) => c.kind === "static").map((c) => c.name).sort();
  const templates = calls.filter((c) => c.kind === "template");
  check("invoke scanner finds literals incl. nested generics + multiline", JSON.stringify(staticNames) === JSON.stringify(["alpha", "beta", "delta", "gamma"]));
  check("invoke scanner skips comments, strings, declarations and member calls", calls.length === 5);
  check("invoke scanner detects template placeholder", templates.length === 1 && templates[0].placeholders.join(",") === "app");

  const exportSample = `
import { invoke } from "@tauri-apps/api/core";
import { invoke as invokeAlias } from "@tauri-apps/api/core";
export { invoke };
export { invoke as reExported } from "@tauri-apps/api/core";
export const run = () => invoke("exported_arrow");
export function run2() { return invoke("exported_fn"); }
export default function () { return invoke<{ ok: boolean }>("exported_default"); }
`;
  const exported = scanInvokeCalls(exportSample).map((c) => c.name);
  check(
    "exported arrow/function bodies still scanned; import and export { ... } declarations skipped",
    JSON.stringify(exported) === JSON.stringify(["exported_arrow", "exported_fn", "exported_default"]),
  );

  const appSpecs = `
export const X = {
  claude: {
    piFamily: false,
  },
  pi: {
    piFamily: true,
  },
  omp: {
    piFamily: true,
  },
  stepcode: {
    piFamily: true,
  },
} as const;
`;
  const domains = parseAppSpecDomains(appSpecs);
  check("appSpecs domain parser", JSON.stringify(domains.piFamily) === JSON.stringify(["pi", "omp", "stepcode"]));
  const srcText = `function f(app: AppIdWith<"piFamily"> = "pi") { return invoke(\`get_\${app}_current_state\`); }`;
  const tplCall = scanInvokeCalls(srcText).find((c) => c.kind === "template");
  const expanded = expandTemplate(tplCall, srcText, domains);
  check(
    "template command expansion uses AppIdWith domain",
    expanded.ok && JSON.stringify(expanded.names.sort()) === JSON.stringify(["get_omp_current_state", "get_pi_current_state", "get_stepcode_current_state"]),
  );

  const rpcSample = `
pub async fn dispatch(ctx: &WebCtx, command: &str, args: Value) -> Result<Value, RpcError> {
    match command {
        "alpha" => Ok(json!({ "x": true })),
        "beta" | "gamma" => {
            match mode {
                "not_a_command" => {}
                "true" => {}
                _ => {
                    let _ = "also_not";
                }
            }
            Ok(json!(null))
        }
        "delta" => {
            if args.get("k").is_some() {
                return Ok(json!({ "text": "}" }));
            }
            Ok(json!([1, 2, 3]))
        }
        other => Err(RpcError::Unsupported(other.to_string())),
    }
}
`;
  const parsed = parseDispatchCommands(rpcSample);
  check(
    "dispatch parser keeps only top-level match arms",
    JSON.stringify([...parsed.commands].sort()) === JSON.stringify(["alpha", "beta", "delta", "gamma"]),
  );
  check("dispatch parser counts non-string arm", parsed.nonStringArms === 1 && parsed.arms === 4);

  const serverSample = `
async fn rpc_handler(State(state): State<Arc<HttpState>>, Json(body): Json<RpcBody>) -> Response {
    if body.cmd == "special_one" {
        return handle_one(&state, body.args).await;
    }
    if body.cmd == "special_two" { return handle_two(&state).await; }
    match rpc::dispatch(&state.ctx, &body.cmd, body.args).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => error.into_response(),
    }
}
async fn rpc_stream(State(state): State<Arc<HttpState>>, Json(body): Json<RpcStreamBody>) -> Response {
    if body.cmd != "stream_x" {
        return json_error(StatusCode::NOT_IMPLEMENTED, "unsupported", "nope");
    }
    ok()
}
`;
  const special = parseSpecialCommands(serverSample);
  check(
    "special commands parser handles rpc_handler == and rpc_stream !=",
    JSON.stringify([...special].sort()) === JSON.stringify(["special_one", "special_two", "stream_x"]),
  );

  const overrides = parseOverrides(`switch (cmd) { case "a": case "b": { return 1; } default: break; }`);
  check("override case parser", overrides.size === 2 && overrides.has("a") && overrides.has("b"));

  console.log(`selftest summary: ${pass} passed, ${fail} failed`);
  return fail === 0 ? 0 : 1;
}

function main() {
  const args = process.argv.slice(2);
  let strict = false;
  let jsonOut = false;
  let selfTest = false;
  let root = process.cwd();
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--strict") strict = true;
    else if (arg === "--json") jsonOut = true;
    else if (arg === "--self-test") selfTest = true;
    else if (arg === "--root") {
      root = path.resolve(args[++i] ?? "");
    } else if (arg.startsWith("--root=")) {
      root = path.resolve(arg.slice("--root=".length));
    } else {
      console.error(`web-parity: unknown argument: ${arg}`);
      process.exitCode = 2;
      return;
    }
  }
  if (selfTest) {
    process.exitCode = runSelfTest();
    return;
  }

  let result;
  try {
    result = analyze(root);
  } catch (error) {
    console.error(`web-parity: 解析失败: ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 2;
    return;
  }

  const ok = result.missing.length === 0 && result.unresolved.length === 0;
  const summary = {
    frontendStaticCommands: result.frontend.staticCount,
    frontendExpandedCommands: result.frontend.expandedCount,
    frontendCommands: result.frontend.commands.size,
    invokeCallsites: result.callsites,
    rpcDispatchCommands: result.rpc.dispatch.size,
    rpcDispatchArms: result.rpc.dispatchArms,
    rpcSpecialCommands: result.rpc.special.size,
    rpcCommands: result.rpc.all.size,
    overrides: result.overrides.size,
    missing: result.missing,
    unresolved: result.unresolved,
    ok,
  };

  if (jsonOut) {
    console.log(JSON.stringify(summary, null, 2));
  } else {
    console.log(
      `前端调用命令: ${summary.frontendCommands}（静态 ${summary.frontendStaticCommands} / 模板展开 ${summary.frontendExpandedCommands}；调用点 ${summary.invokeCallsites}）`,
    );
    console.log(
      `Web RPC 实现: ${summary.rpcCommands}（dispatch ${summary.rpcDispatchCommands} / 特殊处理 ${summary.rpcSpecialCommands}）`,
    );
    console.log(`浏览器覆盖/空操作: ${summary.overrides}`);
    console.log(`未覆盖: ${result.missing.length}`);
    if (result.missing.length > 0) {
      console.log("\n未覆盖命令:");
      for (const name of result.missing) console.log(`  - ${name}`);
    }
    console.log(`未解析动态调用: ${result.unresolved.length}`);
    for (const item of result.unresolved) {
      console.log(`  - ${item.where} ${item.raw}（${item.reason}）`);
    }
    console.log(
      "说明: 只校验命令名有落点，不校验入参/返回/流式/错误语义；语义等价由 Stage 1 黑盒 HTTP 契约测试保证。",
    );
  }

  if (strict && !ok) process.exitCode = 1;
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isEntrypoint) main();

export {
  analyze,
  classifyCommandArg,
  expandTemplate,
  parseAppSpecDomains,
  parseDispatchCommands,
  parseOverrides,
  parseSpecialCommands,
  scanInvokeCalls,
};
