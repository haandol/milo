// `pnpm database migrate` initializes the canonical database schema with the Go schema command
// (`server/cmd/schema`), the same code the installation's schema function runs. It creates what is missing and
// deletes or resets nothing.
import { runGoCommand } from './go-command.js'

const [command] = process.argv.slice(2)
if (command !== 'migrate') throw new Error('Usage: pnpm database migrate')
process.exitCode = runGoCommand('schema')
