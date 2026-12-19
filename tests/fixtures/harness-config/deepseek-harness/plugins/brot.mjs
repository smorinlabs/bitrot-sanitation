// The T4 DeepSeek Harness Cordis plugin shape (docs/hook-contract.md §2, DeepSeek Harness).
import { spawn } from "node:child_process";

export const name = "brot";

export function apply(ctx) {
  const run = (event, payload) => {
    const child = spawn("brot", ["hook", "deepseek-harness", event], {
      stdio: ["pipe", "pipe", "ignore"],
    });
    child.stdin.end(JSON.stringify(payload));
  };
  ctx.on("tools/result", (exec, result) => run("tool-after", { exec, result }));
}
