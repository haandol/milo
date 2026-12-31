// `bun run local:setup` creates what the local installation keeps its state in, the canonical DynamoDB table and the
// private, versioned bucket, with the server's command `local-setup`; `bun run local:up` runs it after the services
// start. It creates what is missing and deletes or resets nothing.
import { runServerCommand } from './server-command.js'

process.exitCode = runServerCommand('local-setup')
