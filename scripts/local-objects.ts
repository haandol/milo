// `pnpm local:objects` creates the private, versioned development bucket with the Go command
// (`server/cmd/local-objects`); `pnpm local:up` runs it after the services start.
import { runGoCommand } from './go-command.js'

process.exitCode = runGoCommand('local-objects')
