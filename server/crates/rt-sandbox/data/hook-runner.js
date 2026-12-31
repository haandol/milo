'use strict'
const net = require('node:net')
const { spawn } = require('node:child_process')
const [socketPath, script] = process.argv.slice(1)
const server = net.createServer((client) => {
  const upstream = net.connect(socketPath)
  client.on('error', () => upstream.destroy())
  upstream.on('error', () => client.destroy())
  client.pipe(upstream)
  upstream.pipe(client)
})
server.on('error', () => process.exit(125))
server.listen(0, '127.0.0.1', () => {
  const proxy = 'http://127.0.0.1:' + server.address().port
  const env = { ...process.env, HTTP_PROXY: proxy, HTTPS_PROXY: proxy, ALL_PROXY: proxy, http_proxy: proxy, https_proxy: proxy, all_proxy: proxy, NODE_USE_ENV_PROXY: '1', YARN_HTTP_PROXY: proxy, YARN_HTTPS_PROXY: proxy }
  delete env.NO_PROXY
  delete env.no_proxy
  const child = spawn('/bin/bash', ['-c', script], { stdio: ['ignore', 1, 1], env })
  child.on('error', () => process.exit(126))
  child.on('exit', (code) => {
    server.close()
    process.exit(code === null ? 1 : code)
  })
})
