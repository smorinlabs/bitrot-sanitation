// The companion Pi extension shape (docs/hook-contract.md §2, Pi).
import { spawn } from "node:child_process";

export default function brotExtension(pi: any) {
  const run = (event: string, payload: unknown) => {
    const p = spawn("brot", ["hook", "pi", event], { stdio: ["pipe", "pipe", "ignore"] });
    p.stdin.end(JSON.stringify(payload));
  };
  pi.on("session_start", (event: any, ctx: any) =>
    run("session-start", { type: "session_start", reason: event.reason, sessionId: ctx.sessionManager.getSessionId() }),
  );
}
