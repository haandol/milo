import assert from 'node:assert/strict'
import { test } from 'vitest'
import { containerArguments } from './browser-container.mjs'

test('the browser checks run in the image with the repository, Node.js and Go mounted and no host credential', () => {
  const args = containerArguments({
    image: 'mcr.microsoft.com/playwright:v1.0.0-noble@sha256:' + '0'.repeat(64),
    root: '/work/milo',
    node: '/opt/node/bin/node',
    go: { root: '/opt/go', cache: '/cache/go-build', modules: '/cache/go-mod' },
    environment: {
      MILO_TEST_DYNAMODB_ENDPOINT: 'http://127.0.0.1:8007',
      GOFLAGS: '-mod=readonly',
      AWS_SECRET_ACCESS_KEY: 'secret',
      AWS_CONTAINER_CREDENTIALS_RELATIVE_URI: '/v2/credentials',
      GITHUB_TOKEN: 'token',
    },
    user: { uid: 1000, gid: 1000 },
    command: ['/opt/node/bin/node', '/work/milo/node_modules/@playwright/test/cli.js', 'test', 'a.spec.ts'],
  })
  const image = args.indexOf('mcr.microsoft.com/playwright:v1.0.0-noble@sha256:' + '0'.repeat(64))
  assert.deepEqual(args.slice(image + 1), [
    '/opt/node/bin/node',
    '/work/milo/node_modules/@playwright/test/cli.js',
    'test',
    'a.spec.ts',
  ])
  const options = args.slice(0, image)
  const values = (flag) => options.flatMap((value, index) => (options[index - 1] === flag ? [value] : []))
  assert.deepEqual(values('--volume').sort(), [
    '/cache/go-build:/milo-go/cache',
    '/cache/go-mod:/milo-go/modules',
    '/opt/go:/opt/go:ro',
    '/opt/node:/opt/node:ro',
    '/work/milo:/work/milo',
  ])
  assert.deepEqual(values('--network'), ['host'])
  assert.deepEqual(values('--workdir'), ['/work/milo'])
  assert.deepEqual(values('--user'), ['1000:1000'])
  const passed = values('--env')
  assert.ok(passed.includes('MILO_TEST_DYNAMODB_ENDPOINT') && passed.includes('GOFLAGS'))
  // Go's caches are where the container's user can reach them, not under the host's home.
  assert.ok(passed.includes('GOCACHE=/milo-go/cache') && passed.includes('GOMODCACHE=/milo-go/modules'))
  assert.ok(passed.some((value) => value.startsWith('PATH=/opt/node/bin:/opt/go/bin:')))
  for (const name of ['AWS_SECRET_ACCESS_KEY', 'AWS_CONTAINER_CREDENTIALS_RELATIVE_URI', 'GITHUB_TOKEN'])
    assert.ok(!passed.some((value) => value === name || value.startsWith(name + '=')), name)
})
