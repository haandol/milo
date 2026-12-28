// `bun run operator <create-user|disable-user|check|runtime-check>` manages the local installation's users with the
// Go operator command (`server/cmd/operator`); runtime-check records the Code Runtime's readiness once.
import { runGoCommand } from './go-command.js'

process.exitCode = runGoCommand('operator', process.argv.slice(2))
