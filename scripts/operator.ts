// `bun run operator <create-user|disable-user|check|runtime-check>` manages the local installation's users with the
// server's command `operator`; runtime-check records the Code Runtime's readiness once.
import { runServerCommand } from './server-command.js'

process.exitCode = runServerCommand('operator', process.argv.slice(2))
