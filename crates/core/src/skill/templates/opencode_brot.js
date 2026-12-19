// brot plugin for OpenCode (V2 server plugin, no dependencies).
// Install: `brot skill install --harness opencode` or copy/symlink into ~/.config/opencode/plugins/.
// Every handler forwards the object OpenCode gave it to
// `brot hook opencode <event>` on stdin. Missing brot, spawn failures, and
// malformed stdout fail open; only an explicit pre-tool guard `"deny"` throws
// into OpenCode to block a raw delete.

import fs from "node:fs";
import path from "node:path";

const startedRoots = new Set(); // sessions brot has seen start
const liveRootsByDir = new Map(); // directory -> Set<sessionID> open in that workspace
const pendingContext = new Map(); // sessionID -> Array<string> hook text not yet shown
const writeExistedBefore = new Map(); // callKey -> boolean pre-stat for write tool

const MAX_PENDING_ITEMS = 4;
const MAX_PENDING_BYTES = 8192;
const MAX_WRITE_STAT_KEYS = 256;

function dirKey(directory) {
  return typeof directory === "string" && directory ? directory : "__default__";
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

function removeLiveRoot(sessionID) {
  if (!sessionID) return;
  startedRoots.delete(sessionID);
  pendingContext.delete(sessionID);
  for (const [k, set] of liveRootsByDir) {
    set.delete(sessionID);
    if (set.size === 0) liveRootsByDir.delete(k);
  }
}

// A new root session after /clear replaces the old one in the same workspace.
// OpenCode does not say which, so name it only when exactly one other root
// is live in the same directory: multiple windows sharing a repo or unrelated
// repos sharing one `opencode serve` daemon send nothing.
function clearedFrom(sessionID, directory) {
  const roots = liveRootsFor(directory);
  const others = [...roots].filter((id) => id !== sessionID);
  roots.add(sessionID);
  if (others.length !== 1) return undefined;
  roots.delete(others[0]);
  return others[0];
}

async function brot(event, payload, wait) {
  try {
    const input = JSON.stringify(payload);
    if (typeof input !== "string") return "";
    if (globalThis.Bun && typeof globalThis.Bun.spawn === "function") {
      const p = globalThis.Bun.spawn(["brot", "hook", "opencode", event], {
        stdin: "pipe",
        stdout: wait ? "pipe" : "ignore",
        stderr: "ignore",
      });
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
      const p = spawn("brot", ["hook", "opencode", event], {
        stdio: ["pipe", wait ? "pipe" : "ignore", "ignore"],
      });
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

// OpenCode does not deliver a root session's own session.created to plugins,
// so the first sign of a root session starts it.
async function startRoot(sessionID, directory) {
  if (!sessionID || startedRoots.has(sessionID)) return;
  startedRoots.add(sessionID);
  // Only a delivered session.created can be a /clear (P17 capture); a root
  // first seen through its tool events is counted as live, never linked.
  liveRootsFor(directory).add(sessionID);
  const payload = directory
    ? { data: { sessionID }, directory }
    : { data: { sessionID } };
  keepContext(sessionID, await brot("session-created", payload, true));
}

function writeStatKey(e) {
  const sid = e && e.sessionID ? String(e.sessionID) : "";
  const cid = e && (e.callID || e.id) ? String(e.callID || e.id) : "";
  const p = e && e.input && typeof e.input.path === "string" ? e.input.path : "";
  return `${sid}\0${cid}\0${p}`;
}

function resolveToolDirectory(ctx, e) {
  return (
    (e && e.data && e.data.location && e.data.location.directory) ||
    (e && e.location && e.location.directory) ||
    (e && e.directory) ||
    (ctx && ctx.location && ctx.location.directory) ||
    ""
  );
}

async function resolveForkParent(ctx, e) {
  if (e && typeof e.forkedFrom === "string" && e.forkedFrom) return e.forkedFrom;
  if (e && typeof e.parentID === "string" && e.parentID) return e.parentID;
  const getter = ctx && ctx.session && typeof ctx.session.get === "function" ? ctx.session.get : null;
  if (!getter || !e || !e.sessionID) return undefined;
  try {
    const info = await getter.call(ctx.session, e.sessionID);
    const parent =
      info &&
      (info.fork_session_id ||
        info.forkSessionID ||
        info.forkedFrom ||
        info.parentID ||
        (info.data && (info.data.fork_session_id || info.data.forkSessionID || info.data.parentID)));
    return typeof parent === "string" && parent && parent !== e.sessionID ? parent : undefined;
  } catch {
    return undefined;
  }
}

export default {
  id: "brot",
  async setup(ctx) {
    const controller = new AbortController();
    const setupDir = ctx.location && ctx.location.directory;

    void (async () => {
      try {
        for await (const ev of ctx.event.subscribe({ signal: controller.signal })) {
          try {
            const type = ev && ev.type;
            const evDir =
              (ev && ev.data && ev.data.location && ev.data.location.directory) ||
              (ev && ev.location && ev.location.directory) ||
              (ev && ev.directory) ||
              (ctx.location && ctx.location.directory);
            if (type === "session.created") {
              const id = ev.data && ev.data.sessionID;
              if (id) startedRoots.add(id);
              const base = evDir && !ev.directory ? { ...ev, directory: evDir } : ev;
              if (ev.data && ev.data.parentID) void brot("session-created", base, false);
              else if (id) {
                const old = clearedFrom(id, evDir);
                keepContext(id, await brot("session-created", old ? { ...base, clearedFrom: old } : base, true));
              }
            } else if (type === "session.deleted") {
              if (ev.data && ev.data.sessionID) removeLiveRoot(ev.data.sessionID);
              void brot("session-deleted", ev, false);
            } else if (type === "location.shutdown") {
              const roots = [...liveRootsFor(evDir)];
              liveRootsByDir.delete(dirKey(evDir));
              for (const sid of roots) {
                startedRoots.delete(sid);
                pendingContext.delete(sid);
                void brot("location-shutdown", evDir ? { sessionID: sid, directory: evDir } : { sessionID: sid }, false);
              }
            } else if (type === "session.compaction.ended") {
              const id = ev.data && ev.data.sessionID;
              if (id) keepContext(id, await brot("post-compact", ev, true));
              else void brot("post-compact", ev, false);
            } else if (typeof type === "string" && type.startsWith("session.execution.") && type !== "session.execution.started") {
              void brot("execution-ended", ev, false);
            }
          } catch {}
        }
      } catch {}
    })();

    ctx.tool.hook("execute.before", async (e) => {
      if (!e) return;
      const directory = resolveToolDirectory(ctx, e);
      if (e.tool === "write") {
        // Pre-stat write target in-process using the exact same directory
        // precedence as `crates/core/src/hook/opencode.rs` so execute.after
        // passes a reliable `existedBefore` signal (`C301`).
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
              writeExistedBefore.set(writeStatKey(e), existed);
            }
          }
        }
        return;
      }
      if (e.tool !== "shell") return;
      const payload = directory && !e.directory ? { ...e, directory } : e;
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
      const directory = resolveToolDirectory(ctx, e);
      await startRoot(e.sessionID, directory);
      let payload = directory && !e.directory ? { ...e, directory } : e;
      if (e.tool === "write") {
        const key = writeStatKey(e);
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
      if (!e || !e.sessionID) return;
      const directory = resolveToolDirectory(ctx, e);
      startedRoots.add(e.sessionID);
      liveRootsFor(directory).add(e.sessionID);
      const forkedFrom = await resolveForkParent(ctx, e);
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
      const roots = [...liveRootsFor(setupDir)];
      liveRootsByDir.delete(dirKey(setupDir));
      const pending = roots.map((sid) => {
        startedRoots.delete(sid);
        pendingContext.delete(sid);
        return brot(
          "location-shutdown",
          setupDir ? { sessionID: sid, directory: setupDir } : { sessionID: sid },
          false,
        );
      });
      return Promise.all(pending);
    };
  },
};
