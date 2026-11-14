// The T4 OpenCode plugin's shape (docs/hook-contract.md §2, OpenCode).
export default {
  id: "brot",
  async setup(ctx) {
    const run = (event, input) =>
      Bun.spawn(["brot", "hook", "opencode", event], { stdin: new Blob([JSON.stringify(input)]) });
    ctx.tool.hook("execute.after", (input) => run("tool-after", input));
  },
};
