import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { DEFAULT_PROVIDER_ORIGINS } from '../plugins/milo/scripts/lib/installation.mjs'
import { MILO_ROOT, PLUGIN_ROOT } from './support/setup-plugin.js'

const json = (path: string) => JSON.parse(readFileSync(path, 'utf8'))
const claude = spawnSync('claude', ['--version'], { encoding: 'utf8' }).status === 0

describe('the setup plugin package', () => {
  it('ships one skill under one name and version for Claude Code and Codex, listed by the repository’s marketplaces', () => {
    const forClaude = json(join(PLUGIN_ROOT, '.claude-plugin/plugin.json'))
    const forCodex = json(join(PLUGIN_ROOT, '.codex-plugin/plugin.json'))
    expect(forCodex.name).toBe(forClaude.name)
    expect(forCodex.version).toBe(forClaude.version)
    expect(forCodex.skills).toBe('./skills/')
    expect(existsSync(join(PLUGIN_ROOT, 'skills/setup/SKILL.md'))).toBe(true)
    expect(readFileSync(join(PLUGIN_ROOT, 'skills/setup/SKILL.md'), 'utf8')).toMatch(/^---\nname: setup\n/)
    const marketplace = json(join(MILO_ROOT, '.claude-plugin/marketplace.json'))
    expect(marketplace.plugins).toEqual([
      expect.objectContaining({ name: forClaude.name, source: './plugins/milo', version: forClaude.version }),
    ])
    const codex = json(join(MILO_ROOT, '.agents/plugins/marketplace.json'))
    expect(codex.plugins).toEqual([
      expect.objectContaining({ name: forClaude.name, source: { source: 'local', path: './plugins/milo' } }),
    ])
  })

  it('keeps the installation’s default provider origins as the template declares them', () => {
    const compute = readFileSync(join(MILO_ROOT, 'packages/infra/src/compute.ts'), 'utf8')
    const declared = /'ProviderOrigins',\s*\{[^}]*default:\s*'([^']+)'/.exec(compute)?.[1]
    expect(declared?.split(',')).toEqual(DEFAULT_PROVIDER_ORIGINS)
  })

  it('runs as a program and answers a malformed command with a failure category alone', () => {
    const result = spawnSync(
      process.execPath,
      [join(PLUGIN_ROOT, 'scripts/milo-setup.mjs'), 'deploy-everything'],
      { encoding: 'utf8' }
    )
    expect(result.status).toBe(1)
    expect(result.stderr).toBe('')
    expect(JSON.parse(result.stdout)).toMatchObject({ ok: false, failure: { category: 'invalid_input' } })
  })

  it.skipIf(!claude)('passes Claude Code’s plugin and marketplace validation', () => {
    for (const path of [PLUGIN_ROOT, MILO_ROOT])
      expect(() =>
        execFileSync('claude', ['plugin', 'validate', path], { encoding: 'utf8', timeout: 60_000 })
      ).not.toThrow()
  })
})
