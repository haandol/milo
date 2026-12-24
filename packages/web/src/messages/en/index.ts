import type { Catalog } from '../../language.js'
import { console } from './console.js'
import { labels } from './labels.js'
import { supplied } from './supplied.js'

const catalog: Catalog = { console, supplied, labels }
export default catalog
