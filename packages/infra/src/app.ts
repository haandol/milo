import { platformConfig, stackNames } from './config.js'
import { EdgeStack } from './edge-stack.js'
import { FoundationStack } from './foundation-stack.js'
import { offlineApp, synthesizeOffline } from './offline-app.js'
import { PlatformStack } from './platform-stack.js'

// The installation's own settings and their defaults belong to config.ts. Milo's own CI is a separate app
// (ci-app.ts) that this one never synthesizes.
const app = offlineApp('cdk.out')
const config = platformConfig((key) => app.node.tryGetContext(key))
// The namespace names the stacks, so installations of different namespaces live side by side.
const names = stackNames(config.namespace)
new EdgeStack(app, names.edge, { namespace: config.namespace, env: { region: 'us-east-1' } })
const foundation = new FoundationStack(app, names.foundation, { config, env: { region: config.region } })
new PlatformStack(app, names.platform, { config, foundation, env: { region: config.region } })
console.log(`Synthesized account-neutral Milo templates in ${synthesizeOffline(app)}`)
