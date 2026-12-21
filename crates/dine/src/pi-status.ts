// dine: Pi reports its status to dine through `dine-guest hook`, over the
// sandbox session's own socket, as every other agent's hooks do. Not in
// its terminal output (OSC 7501): dine reads no status from there, since
// any text Pi shows (a README, a web page) could carry such a sequence.
// Written by dine on every boot; changes to it do not last.
import { spawnSync } from "node:child_process";

export default function (pi: any) {
  let running = false;
  // In order and at once: each report is one short connection.
  const hook = (state: string) => {
    try {
      spawnSync("/usr/local/bin/dine-guest", ["hook", state], { stdio: "ignore", timeout: 5000 });
    } catch {}
  };
  pi.on("agent_start", () => {
    running = true;
    hook("working");
  });
  // A dialog waits for the person.
  pi.on("ui_prompt_start", () => hook("needs_input"));
  pi.on("ui_prompt_end", () => hook(running ? "working" : "pi-idle"));
  // Pi will not go on by itself: done, or waiting, by its last message.
  pi.on("agent_settled", () => {
    running = false;
    hook("pi-idle");
  });
}
