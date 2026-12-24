// Writes ../zones.json: every time zone identifier Intl.DateTimeFormat (ICU) takes, one spelling per name, with
// the zone ICU reads for it (its canonical identifier), so the server accepts and reads exactly the names the
// TypeScript server accepts. The candidates are ICU's supported zones, the embedded database's names and the
// legacy aliases ICU knows besides, found among the strings of the Node.js binary. Run from the repository root:
//   pnpm exec tsx server/internal/tz/testdata/generate.ts
import { execFileSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'

const here = import.meta.dirname
const root = join(here, '../../../..')
const read = (zone: string) => {
  try {
    return new Intl.DateTimeFormat('en-US', { timeZone: zone }).resolvedOptions().timeZone
  } catch {
    return null
  }
}
const database = execFileSync('unzip', ['-Z1', join(root, 'server/internal/tz/zoneinfo.zip')], {
  encoding: 'utf8',
})
  .trim()
  .split('\n')
const candidates = new Set<string>([...Intl.supportedValuesOf('timeZone'), ...database])
for (const flags of [[], ['-el']])
  for (const name of execFileSync('strings', ['-n', '3', ...flags, process.execPath], {
    encoding: 'utf8',
    maxBuffer: 1 << 30,
  }).split('\n'))
    if (/^[A-Za-z][A-Za-z0-9_+-]*(\/[A-Za-z0-9_+-]+){0,2}$/.test(name)) candidates.add(name)
const accepted = new Map<string, [string, string]>()
for (const name of [...candidates].sort()) {
  const canonical = read(name)
  if (canonical === null || /^[+-]/.test(name)) continue
  const key = name.toLowerCase()
  // One spelling per name: the zone database's, else the first ICU accepts.
  if (!accepted.has(key) || database.includes(name)) accepted.set(key, [name, canonical])
}
const order = ([a]: [string, string], [b]: [string, string]) => (a < b ? -1 : a > b ? 1 : 0)
const all = [...accepted.values()].sort(order)
// A name ICU reads from data the embedded database does not hold (the SystemV zones) is refused: the server would
// otherwise compute its times from no data.
const readable = ([, canonical]: [string, string]) => canonical === 'UTC' || database.includes(canonical)
const zones = all.filter(readable)
writeFileSync(join(here, '../zones.json'), JSON.stringify(zones) + '\n')
writeFileSync(join(here, 'refused.json'), JSON.stringify(all.filter((zone) => !readable(zone))) + '\n')
console.log(`${zones.length} names, ${all.length - zones.length} refused`)
