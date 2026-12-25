// The browser checks inside a container image instead of on the host, for a host Playwright cannot install
// browsers on (Amazon Linux, the CI's build host). The image is the official Playwright image of the locked
// `@playwright/test` version, which holds the browsers and their system libraries; the checks are the same.
import { dirname } from 'node:path'

/** Where the container sees Go's build and module caches. */
export const CONTAINER_GO_CACHE = '/milo-go/cache'
export const CONTAINER_GO_MODULES = '/milo-go/modules'

/**
 * The `docker run` arguments that run `command` in `image` as the current user. The repository, this Node.js
 * and Go installation are mounted at their own paths and Go's caches under /milo-go, read-only except the
 * repository and the caches, and the container shares the host's network so the fixture servers reach the loopback
 * DynamoDB. Only the `MILO_` settings and Go's own variables pass in; no credential of the host does.
 */
export function containerArguments({ image, root, node, go, environment, user, command }) {
  const passed = Object.keys(environment)
    .filter((name) => /^(MILO_|GO[A-Z0-9_]*$|CGO_)/.test(name))
    .sort()
  const mounts = [
    ['--volume', `${root}:${root}`],
    ['--volume', `${dirname(dirname(node))}:${dirname(dirname(node))}:ro`],
    ['--volume', `${go.root}:${go.root}:ro`],
    // Go's caches at paths of their own: the host's may sit under a home the container's user cannot enter.
    ['--volume', `${go.cache}:${CONTAINER_GO_CACHE}`],
    ['--volume', `${go.modules}:${CONTAINER_GO_MODULES}`],
  ]
  return [
    'run',
    '--rm',
    '--init',
    '--network',
    'host',
    '--ipc',
    'host',
    '--user',
    `${user.uid}:${user.gid}`,
    '--workdir',
    root,
    ...mounts.flat(),
    '--env',
    'HOME=/tmp',
    '--env',
    `PATH=${dirname(node)}:${go.root}/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`,
    '--env',
    `GOCACHE=${CONTAINER_GO_CACHE}`,
    '--env',
    `GOMODCACHE=${CONTAINER_GO_MODULES}`,
    ...passed.filter((name) => !['GOCACHE', 'GOMODCACHE'].includes(name)).flatMap((name) => ['--env', name]),
    image,
    ...command,
  ]
}
