// brot plugin for OpenCode (V2 server plugin, no dependencies).
// Install: `opencode plugin add 'github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode'`,
// `brot skill install --harness opencode`, or symlink into ~/.config/opencode/plugins/.
// Every handler forwards the object OpenCode gave it to
// `brot hook opencode <event>` on stdin. Missing brot, spawn failures, and
// malformed stdout fail open; only an explicit pre-tool guard `"deny"` throws
// into OpenCode to block a raw delete.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const startedRoots = new Set(); // sessions brot has seen start
const liveRootsByDir = new Map(); // directory -> Set<sessionID> open in that workspace
const pendingContext = new Map(); // sessionID -> Array<string> hook text not yet shown
const writeExistedBefore = new Map(); // callKey -> boolean pre-stat for write tool
const sessionDirs = new Map(); // sessionID -> last known absolute workspace directory

const MAX_PENDING_ITEMS = 4;
const MAX_PENDING_BYTES = 8192;
const MAX_WRITE_STAT_KEYS = 256;

const pluginRoot = (() => {
  try {
    return path.dirname(fs.realpathSync(fileURLToPath(import.meta.url)));
  } catch {
    try {
      return path.dirname(fileURLToPath(import.meta.url));
    } catch {
      return "";
    }
  }
})();

function spawnEnv() {
  if (!pluginRoot || process.env.PLUGIN_ROOT) return undefined;
  return { ...process.env, PLUGIN_ROOT: pluginRoot };
}

// Match Rust `crates/core/src/hook/json.rs::path_at`: accept only absolute paths (`NEW-M1`).
function absDir(val) {
  return typeof val === "string" && path.isAbsolute(val) ? val : "";
}

function rememberDir(sessionID, dir) {
  const clean = absDir(dir);
  if (sessionID && clean) {
    sessionDirs.set(sessionID, clean);
  }
}

function dirKey(directory) {
  const clean = absDir(directory);
  return clean || "__default__";
}

function liveRootsFor(directory) {
  const key = dirKey(directory);
  let set = liveRootsByDir.get(key);
  if (!set) {
    set = new Set();
    liveRootsByDir.set(key, set);
  }
  return set;
}

function evictSessionState(sessionID) {
  if (!sessionID) return;
  startedRoots.delete(sessionID);
  pendingContext.delete(sessionID);
  sessionDirs.delete(sessionID);
  for (const [k, set] of liveRootsByDir) {
    set.delete(sessionID);
    if (set.size === 0) liveRootsByDir.delete(k);
  }
}

// A new root session after /clear replaces the old one in the same workspace.
// OpenCode does not say which, so name it only when exactly one other root
// is live in the same directory: multiple windows sharing a repo or unrelated
// repos sharing one `opencode serve` daemon send nothing.
function clearedFrom(sessionID, directory, instanceRoots) {
  const roots = liveRootsFor(directory);
  const others = [...roots].filter((id) => id !== sessionID);
  roots.add(sessionID);
  if (others.length !== 1) return undefined;
  const old = others[0];
  roots.delete(old);
  // Evict replaced predecessor's cached state so pending context never leaks (`L2`).
  startedRoots.delete(old);
  pendingContext.delete(old);
  sessionDirs.delete(old);
  if (instanceRoots) instanceRoots.delete(old);
  return old;
}

async function brot(event, payload, wait) {
  try {
    const input = JSON.stringify(payload);
    if (typeof input !== "string") return "";
    const env = spawnEnv();
    if (globalThis.Bun && typeof globalThis.Bun.spawn === "function") {
      const opts = {
        stdin: "pipe",
        stdout: wait ? "pipe" : "ignore",
        stderr: "ignore",
      };
      if (env) opts.env = env;
      const p = globalThis.Bun.spawn(["brot", "hook", "opencode", event], opts);
      p.stdin.write(input);
      p.stdin.end();
      if (!wait) {
        await p.exited;
        return "";
      }
      const out = await new Response(p.stdout).text();
      await p.exited;
      return out;
    }
    const { spawn } = await import("node:child_process");
    return await new Promise((resolve) => {
      const opts = {
        stdio: ["pipe", wait ? "pipe" : "ignore", "ignore"],
      };
      if (env) opts.env = env;
      const p = spawn("brot", ["hook", "opencode", event], opts);
      let out = "";
      p.on("error", () => resolve(""));
      if (wait) p.stdout.on("data", (d) => (out += d));
      p.on("close", () => resolve(wait ? out : ""));
      p.stdin.on("error", () => {});
      p.stdin.end(input);
    });
  } catch {
    return ""; // brot missing or failed: never break the session (DG-01)
  }
}

function truncateUtf8(str, maxBytes) {
  const buf = Buffer.from(str, "utf8");
  if (buf.length <= maxBytes) return str;
  let end = maxBytes;
  // Walk back past any UTF-8 continuation bytes (10xxxxxx) and incomplete lead byte.
  while (end > 0 && (buf[end] & 0xc0) === 0x80) end--;
  return buf.subarray(0, end).toString("utf8");
}

function appendContext(sessionID, text) {
  if (!sessionID || !text) return;
  const bounded = truncateUtf8(text, MAX_PENDING_BYTES);
  const list = pendingContext.get(sessionID) || [];
  list.push(bounded);
  while (list.length > MAX_PENDING_ITEMS) list.shift();
  while (list.length > 1 && Buffer.byteLength(list.join("\n"), "utf8") > MAX_PENDING_BYTES) {
    list.shift();
  }
  pendingContext.set(sessionID, list);
}

function keepContext(sessionID, out) {
  for (const line of out.split("\n")) {
    if (!line.trim()) continue;
    try {
      const v = JSON.parse(line);
      if (v && typeof v.context === "string" && v.context) appendContext(sessionID, v.context);
    } catch {}
  }
}

function parseDecision(out) {
  for (const line of out.split("\n")) {
    if (!line.trim()) continue;
    try {
      const v = JSON.parse(line);
      if (v && typeof v === "object" && !Array.isArray(v)) return v;
    } catch {}
  }
  return null;
}

// Match Rust `crates/core/src/hook/opencode.rs` directory precedence (`NEW-M1`):
// `/data/location/directory` -> `/location/directory` -> `/directory`, falling
// back to remembered session directory or `ctx.location.directory` (absolute only).
function resolveEventDirectory(ctx, e) {
  const sid = e && (e.sessionID || (e.data && e.data.sessionID));
  return (
    absDir(e && e.data && e.data.location && e.data.location.directory) ||
    absDir(e && e.location && e.location.directory) ||
    absDir(e && e.directory) ||
    absDir(sid && sessionDirs.get(sid)) ||
    absDir(ctx && ctx.location && ctx.location.directory)
  );
}

function withResolvedDirectory(e, directory) {
  if (!directory) return e;
  // Attach top-level `directory` when missing or non-absolute so Rust sees the same dir.
  if (absDir(e && e.directory)) return e;
  return { ...e, directory };
}

function writeStatKey(e, directory) {
  const sid = e && e.sessionID ? String(e.sessionID) : "";
  const cid = e && (e.callID || e.id) ? String(e.callID || e.id) : "";
  const p = e && e.input && typeof e.input.path === "string" ? e.input.path : "";
  return `${sid}\0${cid}\0${directory}\0${p}`;
}

async function resolveForkInfo(ctx, e) {
  let forkedFrom =
    (e && typeof e.forkedFrom === "string" && e.forkedFrom) ||
    (e && typeof e.parentID === "string" && e.parentID) ||
    undefined;
  let directory =
    absDir(e && e.data && e.data.location && e.data.location.directory) ||
    absDir(e && e.location && e.location.directory) ||
    absDir(e && e.directory) ||
    undefined;
  const getter = ctx && ctx.session && typeof ctx.session.get === "function" ? ctx.session.get : null;
  if (getter && e && e.sessionID) {
    try {
      const info = await getter.call(ctx.session, { sessionID: e.sessionID });
      if (!forkedFrom && info) {
        const parent =
          (info.fork && info.fork.sessionID) ||
          info.fork_session_id ||
          info.forkSessionID ||
          info.forkedFrom ||
          info.parentID ||
          (info.data && (info.data.fork_session_id || info.data.forkSessionID || info.data.parentID));
        if (typeof parent === "string" && parent && parent !== e.sessionID) {
          forkedFrom = parent;
        }
      }
      if (!directory && info && info.location) {
        const infoDir = absDir(info.location.directory);
        if (infoDir) directory = infoDir;
      }
    } catch {}
  }
  directory =
    directory ||
    absDir(e && e.sessionID && sessionDirs.get(e.sessionID)) ||
    absDir(ctx && ctx.location && ctx.location.directory) ||
    undefined;
  return { forkedFrom, directory };
}

export default {
  id: "brot",
  async setup(ctx) {
    const controller = new AbortController();
    const setupDir = absDir(ctx && ctx.location && ctx.location.directory);
    // Track sessions owned by this plugin instance with their actual directory
    // so disposal cleans up cross-directory sessions too (`NEW-M2`).
    const instanceRoots = new Map(); // sessionID -> directory

    function trackInstanceRoot(sessionID, directory) {
      if (!sessionID) return;
      const clean = absDir(directory);
      liveRootsFor(clean).add(sessionID);
      rememberDir(sessionID, clean);
      instanceRoots.set(sessionID, clean);
    }

    // OpenCode does not deliver a root session's own session.created to plugins
    // during one-shot `opencode run --standalone`, so the first sign of a root
    // session starts it.
    async function startRoot(sessionID, directory) {
      if (!sessionID || startedRoots.has(sessionID)) return;
      startedRoots.add(sessionID);
      // Only a delivered session.created can be a /clear (P17 capture); a root
      // first seen through its tool events is counted as live, never linked.
      trackInstanceRoot(sessionID, directory);
      const payload = directory
        ? { data: { sessionID }, directory }
        : { data: { sessionID } };
      keepContext(sessionID, await brot("session-created", payload, true));
    }

    void (async () => {
      try {
        for await (const ev of ctx.event.subscribe({ signal: controller.signal })) {
          try {
            const type = ev && ev.type;
            const evDir = resolveEventDirectory(ctx, ev);
            if (type === "session.created") {
              const id = ev.data && ev.data.sessionID;
              rememberDir(id, evDir);
              if (id) startedRoots.add(id);
              const base = withResolvedDirectory(ev, evDir);
              if (ev.data && ev.data.parentID) void brot("session-created", base, false);
              else if (id) {
                const old = clearedFrom(id, evDir, instanceRoots);
                instanceRoots.set(id, evDir);
                keepContext(id, await brot("session-created", old ? { ...base, clearedFrom: old } : base, true));
              }
            } else if (type === "session.forked") {
              const id = ev.data && ev.data.sessionID;
              if (id && !startedRoots.has(id)) {
                startedRoots.add(id);
                trackInstanceRoot(id, evDir);
                const base = withResolvedDirectory(ev, evDir);
                keepContext(id, await brot("session-forked", base, true));
              }
            } else if (type === "session.deleted") {
              const id = ev.data && ev.data.sessionID;
              if (id) {
                evictSessionState(id);
                instanceRoots.delete(id);
              }
              void brot("session-deleted", ev, false);
            } else if (type === "location.shutdown") {
              const roots = [...liveRootsFor(evDir)];
              liveRootsByDir.delete(dirKey(evDir));
              for (const sid of roots) {
                evictSessionState(sid);
                instanceRoots.delete(sid);
                void brot("location-shutdown", evDir ? { sessionID: sid, directory: evDir } : { sessionID: sid }, false);
              }
            } else if (type === "session.compaction.ended") {
              const id = ev.data && ev.data.sessionID;
              rememberDir(id, evDir);
              if (id) keepContext(id, await brot("post-compact", ev, true));
              else void brot("post-compact", ev, false);
            } else if (
              typeof type === "string" &&
              type.startsWith("session.execution.") &&
              type !== "session.execution.started"
            ) {
              void brot("execution-ended", ev, false);
            }
          } catch {}
        }
      } catch {}
    })();

    ctx.tool.hook("execute.before", async (e) => {
      if (!e) return;
      const directory = resolveEventDirectory(ctx, e);
      if (e.tool === "write") {
        // Pre-stat write target in-process using the exact same absolute-path
        // precedence as `crates/core/src/hook/opencode.rs` (`M3`, `NEW-M1`).
        const rawPath = e.input && typeof e.input.path === "string" ? e.input.path : "";
        if (rawPath) {
          const full = path.isAbsolute(rawPath)
            ? rawPath
            : directory
              ? path.resolve(directory, rawPath)
              : "";
          if (full) {
            if (writeExistedBefore.size >= MAX_WRITE_STAT_KEYS) {
              const oldest = writeExistedBefore.keys().next().value;
              if (oldest !== undefined) writeExistedBefore.delete(oldest);
            }
            let existed;
            try {
              fs.lstatSync(full);
              existed = true;
            } catch (err) {
              if (err && err.code === "ENOENT") {
                existed = false;
              }
            }
            if (typeof existed === "boolean") {
              writeExistedBefore.set(writeStatKey(e, directory), existed);
            }
          }
        }
        return;
      }
      if (e.tool !== "shell") return;
      const payload = withResolvedDirectory(e, directory);
      const out = await brot("pre-tool", payload, true);
      const parsed = parseDecision(out);
      if (!parsed) return;
      if (parsed.decision === "deny") {
        throw new Error(
          typeof parsed.reason === "string" && parsed.reason
            ? parsed.reason
            : "command blocked by pre-tool guard",
        );
      }
      if (parsed.decision === "warn") {
        const msg =
          (typeof parsed.context === "string" && parsed.context) ||
          (typeof parsed.reason === "string" && parsed.reason) ||
          "";
        if (msg && e.sessionID) appendContext(e.sessionID, msg);
      }
    });

    ctx.tool.hook("execute.after", async (e) => {
      if (!e) return;
      const directory = resolveEventDirectory(ctx, e);
      await startRoot(e.sessionID, directory);
      let payload = withResolvedDirectory(e, directory);
      if (e.tool === "write") {
        const key = writeStatKey(e, directory);
        if (writeExistedBefore.has(key)) {
          const existedBefore = writeExistedBefore.get(key);
          writeExistedBefore.delete(key);
          if (payload.existedBefore === undefined) {
            payload = { ...payload, existedBefore };
          }
        }
      }
      await brot("tool-after", payload, false);
    });

    ctx.session.hook("fork", async (e) => {
      if (!e || !e.sessionID || startedRoots.has(e.sessionID)) return;
      startedRoots.add(e.sessionID);
      const { forkedFrom, directory } = await resolveForkInfo(ctx, e);
      trackInstanceRoot(e.sessionID, directory);
      const payload = { sessionID: e.sessionID };
      if (forkedFrom) payload.forkedFrom = forkedFrom;
      if (directory) payload.directory = directory;
      keepContext(e.sessionID, await brot("session-forked", payload, true));
    });

    ctx.session.hook("context", (e) => {
      const id = e && (e.sessionID || (e.session && e.session.id));
      const list = id && pendingContext.get(id);
      if (!list || list.length === 0 || !Array.isArray(e.system)) return;
      e.system.push({ type: "text", text: list.join("\n") });
      pendingContext.delete(id);
    });

    return () => {
      controller.abort();
      const toShutdown = new Map(instanceRoots);
      instanceRoots.clear();
      for (const sid of liveRootsFor(setupDir)) {
        if (!toShutdown.has(sid)) toShutdown.set(sid, setupDir);
      }
      liveRootsByDir.delete(dirKey(setupDir));
      const pending = [];
      for (const [sid, dir] of toShutdown) {
        evictSessionState(sid);
        pending.push(
          brot("location-shutdown", dir ? { sessionID: sid, directory: dir } : { sessionID: sid }, false),
        );
      }
      return Promise.all(pending);
    };
  },
};
