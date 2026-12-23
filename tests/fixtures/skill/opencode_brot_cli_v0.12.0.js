// brot-managed: v1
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

const startedRoots = new Map(); // sessionID -> instanceId that reserved/started the session
const liveRootsByDir = new Map(); // directory -> Set<sessionID> open in that workspace
const pendingContext = new Map(); // sessionID -> Array<string> hook text not yet shown
const writeExistedBefore = new Map(); // callKey -> boolean pre-stat for write tool
const sessionDirs = new Map(); // sessionID -> last known absolute workspace directory
const sessionOwners = new Map(); // sessionID -> { instanceId, dir } owning plugin instance (`NEW-M2`)
const closedSessions = new Set(); // recently closed sessions so late async replies never re-queue (`L2`)
let nextInstanceId = 1;

const MAX_PENDING_ITEMS = 4;
const MAX_PENDING_BYTES = 8192;
const MAX_WRITE_STAT_KEYS = 256;
const MAX_CLOSED_SESSIONS = 512;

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

function markClosed(sessionID) {
  if (!sessionID) return;
  if (closedSessions.size >= MAX_CLOSED_SESSIONS) {
    const oldest = closedSessions.values().next().value;
    if (oldest !== undefined) closedSessions.delete(oldest);
  }
  closedSessions.add(sessionID);
}

function evictSessionState(sessionID) {
  if (!sessionID) return;
  startedRoots.delete(sessionID);
  pendingContext.delete(sessionID);
  sessionDirs.delete(sessionID);
  sessionOwners.delete(sessionID);
  markClosed(sessionID);
  for (const [k, set] of liveRootsByDir) {
    set.delete(sessionID);
    if (set.size === 0) liveRootsByDir.delete(k);
  }
}

// A new root session after /clear replaces the old one in the same workspace.
// OpenCode does not say which, so name it only when exactly one other root
// owned by THIS plugin instance is live in the same directory: multiple
// windows, independent instances sharing a server, or unrelated repos send
// nothing (`NEW-M2`, `L2`).
function clearedFrom(sessionID, directory, instanceId) {
  const clean = absDir(directory);
  const roots = liveRootsFor(clean);
  const others = [...roots].filter((id) => id !== sessionID);
  closedSessions.delete(sessionID);
  roots.add(sessionID);
  sessionOwners.set(sessionID, { instanceId, dir: clean });
  if (others.length !== 1) return undefined;
  const old = others[0];
  const owner = sessionOwners.get(old);
  if (!owner || owner.instanceId !== instanceId) return undefined;
  // Evict replaced predecessor's cached state and ownership so pending context
  // never leaks and disposal never shuts it down twice (`L2`, `NEW-M2`).
  evictSessionState(old);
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
    const instanceId = nextInstanceId++;
    let disposed = false;
    // Track in-flight fork reservations so disposal mid-`resolveForkInfo`
    // releases `startedRoots` cleanly (`NEW-M2`, `L2`).
    const pendingForks = new Set();

    function trackInstanceRoot(sessionID, directory) {
      if (!sessionID || disposed) return;
      const clean = absDir(directory);
      closedSessions.delete(sessionID);
      liveRootsFor(clean).add(sessionID);
      rememberDir(sessionID, clean);
      sessionOwners.set(sessionID, { instanceId, dir: clean });
    }

    function keepContextIfAlive(sessionID, out) {
      if (!sessionID || disposed || closedSessions.has(sessionID)) return;
      keepContext(sessionID, out);
    }

    function appendContextIfAlive(sessionID, text) {
      if (!sessionID || disposed || closedSessions.has(sessionID)) return;
      appendContext(sessionID, text);
    }

    // OpenCode does not deliver a root session's own session.created to plugins
    // during one-shot `opencode run --standalone`, so the first sign of a root
    // session starts it.
    async function startRoot(sessionID, directory) {
      if (!sessionID || disposed || startedRoots.has(sessionID)) return;
      startedRoots.set(sessionID, instanceId);
      // Only a delivered session.created can be a /clear (P17 capture); a root
      // first seen through its tool events is counted as live, never linked.
      trackInstanceRoot(sessionID, directory);
      const payload = directory
        ? { data: { sessionID }, directory }
        : { data: { sessionID } };
      keepContextIfAlive(sessionID, await brot("session-created", payload, true));
    }

    void (async () => {
      try {
        for await (const ev of ctx.event.subscribe({ signal: controller.signal })) {
          if (disposed) break;
          try {
            const type = ev && ev.type;
            const evDir = resolveEventDirectory(ctx, ev);
            if (type === "session.created") {
              const id = ev.data && ev.data.sessionID;
              const isSubagent = Boolean(ev.data && ev.data.parentID);
              const existingOwner = id ? sessionOwners.get(id) : undefined;
              if (id && !isSubagent && existingOwner && existingOwner.instanceId !== instanceId) {
                // Another live instance already owns this root (e.g., started via
                // tool.execute.after on instance A before a delayed `session.created`
                // reached instance B): suppress duplicate start and preserve owner,
                // while still allowing same-instance session resume (`L2`).
                continue;
              }
              if (id) closedSessions.delete(id);
              rememberDir(id, evDir);
              if (id) startedRoots.set(id, instanceId);
              const base = withResolvedDirectory(ev, evDir);
              if (isSubagent) void brot("session-created", base, false);
              else if (id) {
                const old = clearedFrom(id, evDir, instanceId);
                keepContextIfAlive(
                  id,
                  await brot("session-created", old ? { ...base, clearedFrom: old } : base, true),
                );
              }
            } else if (type === "session.forked") {
              const id = ev.data && ev.data.sessionID;
              if (id && !startedRoots.has(id)) {
                startedRoots.set(id, instanceId);
                trackInstanceRoot(id, evDir);
                const base = withResolvedDirectory(ev, evDir);
                keepContextIfAlive(id, await brot("session-forked", base, true));
              }
            } else if (type === "session.deleted") {
              const id = ev.data && ev.data.sessionID;
              if (id) {
                evictSessionState(id);
              }
              void brot("session-deleted", ev, false);
            } else if (type === "location.shutdown") {
              const roots = [...liveRootsFor(evDir)];
              liveRootsByDir.delete(dirKey(evDir));
              for (const sid of roots) {
                evictSessionState(sid);
                void brot("location-shutdown", evDir ? { sessionID: sid, directory: evDir } : { sessionID: sid }, false);
              }
            } else if (type === "session.compaction.ended") {
              const id = ev.data && ev.data.sessionID;
              rememberDir(id, evDir);
              if (id) keepContextIfAlive(id, await brot("post-compact", ev, true));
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
        if (msg && e.sessionID) appendContextIfAlive(e.sessionID, msg);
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
      if (!e || !e.sessionID || disposed || startedRoots.has(e.sessionID)) return;
      startedRoots.set(e.sessionID, instanceId);
      pendingForks.add(e.sessionID);
      try {
        const { forkedFrom, directory } = await resolveForkInfo(ctx, e);
        if (
          disposed ||
          closedSessions.has(e.sessionID) ||
          startedRoots.get(e.sessionID) !== instanceId
        ) {
          if (
            pendingForks.delete(e.sessionID) &&
            startedRoots.get(e.sessionID) === instanceId &&
            !sessionOwners.has(e.sessionID)
          ) {
            startedRoots.delete(e.sessionID);
          }
          return;
        }
        trackInstanceRoot(e.sessionID, directory);
        const payload = { sessionID: e.sessionID };
        if (forkedFrom) payload.forkedFrom = forkedFrom;
        if (directory) payload.directory = directory;
        keepContextIfAlive(e.sessionID, await brot("session-forked", payload, true));
      } finally {
        pendingForks.delete(e.sessionID);
      }
    });

    ctx.session.hook("context", (e) => {
      const id = e && (e.sessionID || (e.session && e.session.id));
      const list = id && pendingContext.get(id);
      if (!list || list.length === 0 || !Array.isArray(e.system)) return;
      e.system.push({ type: "text", text: list.join("\n") });
      pendingContext.delete(id);
    });

    return () => {
      disposed = true;
      controller.abort();
      for (const sid of pendingForks) {
        if (startedRoots.get(sid) === instanceId && !sessionOwners.has(sid)) {
          startedRoots.delete(sid);
        }
      }
      pendingForks.clear();
      // Only flush sessions currently owned by THIS plugin instance so disposing
      // one instance never terminates another instance's sessions or sends
      // duplicate shutdowns (`NEW-M2`, `L2`).
      const owned = [];
      for (const [sid, owner] of sessionOwners) {
        if (owner.instanceId === instanceId) {
          owned.push([sid, owner.dir]);
        }
      }
      const pending = [];
      for (const [sid, dir] of owned) {
        evictSessionState(sid);
        pending.push(
          brot("location-shutdown", dir ? { sessionID: sid, directory: dir } : { sessionID: sid }, false),
        );
      }
      return Promise.all(pending);
    };
  },
};
