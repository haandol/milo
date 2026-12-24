// Records how Intl.DateTimeFormat (ICU) judges zone names, as the pattern schedule's timeZone rule judges them:
// testdata/zones.json is the judgement of the names ICU takes (server/internal/tz/zones.json) in other
// spellings, of UTC offsets and of names ICU refuses.
// Run from the repository root:
//   pnpm exec tsx server/internal/domain/factory/testdata/zones.ts
import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const here = import.meta.dirname
const root = join(here, '../../../../..')
const takes = (zone: string) => {
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: zone })
    return true
  } catch {
    return false
  }
}
// The names ICU takes, as server/internal/tz/testdata/generate.ts writes them.
const names = (
  JSON.parse(readFileSync(join(root, 'server/internal/tz/zones.json'), 'utf8')) as [string, string][]
).map(([name]) => name)
const probes = new Set<string>()
for (const name of names)
  for (const spelling of [name, name.toLowerCase(), name.toUpperCase()]) probes.add(spelling)
for (const sign of ['+', '-', '−', ''])
  for (const hours of ['00', '09', '9', '23', '24', '99'])
    for (const minutes of ['', ':00', '00', ':30', ':59', ':60', '60', ':0', ':000', ':00:00'])
      probes.add(`${sign}${hours}${minutes}`)
for (const name of [
  '',
  ' ',
  'UTC ',
  ' UTC',
  'Factory',
  'Local',
  'Etc/Unknown',
  'Asia/Hanoi',
  'Asia/Seoul\n',
  'Z',
  'z',
  'UTC+9',
  'GMT+9',
  'Etc/GMT+15',
  'Etc/GMT-15',
  'Asia/Ṡeoul',
  'ASIA/SEOUK',
  'America/New York',
  'US/Pacific/X',
  'posixrules',
  'right/UTC',
  'posix/UTC',
  'Asia/Riyadh87',
  'X'.repeat(100),
  '+09:00 ',
  '+0９00',
])
  probes.add(name)
const judged = [...probes].map((zone) => ({ zone, valid: takes(zone) }))
writeFileSync(join(here, 'zones.json'), JSON.stringify(judged) + '\n')
console.log(`${names.length} names, ${judged.length} probes`)
