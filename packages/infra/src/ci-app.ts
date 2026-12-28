import { CI_ASSEMBLY, CI_STACK_NAME } from './ci-config.js'
import { CiStack } from './ci-stack.js'
import { offlineApp, synthesizeOffline } from './offline-app.js'

// Milo's own development CI, apart from any installation: `bun run ci:deploy` deploys it from this assembly into
// the current account and Region, which the template does not name.
const app = offlineApp(CI_ASSEMBLY)
new CiStack(app, CI_STACK_NAME)
console.log(`Synthesized the account-neutral Milo CI template in ${synthesizeOffline(app)}`)
