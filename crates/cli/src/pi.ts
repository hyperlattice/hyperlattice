import type { ExtensionAPI } from "@earendil-works/pi-coding-agent"
import { spawn } from "node:child_process"

function check(input: string): Promise<string> {
  return new Promise(resolve => {
    const child = spawn("hyperlattice", ["hooks", "check", "pi"], {
      windowsHide: true, timeout: 4000, stdio: ["pipe", "pipe", "ignore"],
    })
    let output = ""
    child.stdout.setEncoding("utf8")
    child.stdout.on("data", (chunk: string) => { output += chunk })
    child.on("error", () => resolve(""))
    child.stdin.on("error", () => resolve(""))
    child.on("close", code => resolve(code === 0 ? output.trim() : ""))
    child.stdin.end(input)
  })
}

export default function hyperlattice(pi: ExtensionAPI) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "edit" && event.toolName !== "write") return
    const reason = await check(JSON.stringify({
      session_id: ctx.sessionManager.getSessionId(), cwd: ctx.cwd,
      tool_input: { path: event.input.path },
    }))
    if (reason) return { block: true, reason }
  })
}
