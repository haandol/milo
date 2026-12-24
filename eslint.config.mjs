import js from '@eslint/js'
import tsParser from '@typescript-eslint/parser'
import ts from '@typescript-eslint/eslint-plugin'
import vue from 'eslint-plugin-vue'
import vueParser from 'vue-eslint-parser'
import prettier from 'eslint-config-prettier'

// The globals of the Node.js runtime, beyond the language's own.
const NODE_GLOBALS = Object.fromEntries(
  [
    'AbortController',
    'AbortSignal',
    'Blob',
    'Buffer',
    'TextDecoder',
    'TextEncoder',
    'URL',
    'URLSearchParams',
    'clearInterval',
    'clearTimeout',
    'console',
    'crypto',
    'fetch',
    'FormData',
    'Headers',
    'performance',
    'process',
    'queueMicrotask',
    'Request',
    'Response',
    'setImmediate',
    'setInterval',
    'setTimeout',
    'structuredClone',
  ].map((name) => [name, 'readonly'])
)

const AS_TEXT = 'Render untrusted content as text: bind it with {{ }} or textContent, never as markup.'
// The properties that turn a string into markup.
const MARKUP = [
  ...['innerHTML', 'outerHTML', 'insertAdjacentHTML', 'createContextualFragment'].map((property) => ({
    property,
    message: AS_TEXT,
  })),
  ...['write', 'writeln'].map((property) => ({ object: 'document', property, message: AS_TEXT })),
]
const REQUESTS =
  'Components do not call the API: emit the intent, and let the console client (console.ts) or a composable make the request.'

const NODE_SCRIPT_RULES = {
  ...js.configs.recommended.rules,
  'no-unused-vars': ['error', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
}

export default [
  {
    // The plugin's bundled definition parser is generated, and kept as it was built.
    ignores: [
      '**/dist/**',
      '**/node_modules/**',
      '**/.local/**',
      '**/cdk.out/**',
      '**/cdk.out.ci/**',
      'plugins/milo/scripts/definitions/parser.mjs',
    ],
  },
  {
    files: ['**/*.ts'],
    languageOptions: { parser: tsParser, ecmaVersion: 'latest', sourceType: 'module' },
    plugins: { '@typescript-eslint': ts },
    rules: {
      ...js.configs.recommended.rules,
      ...ts.configs.recommended.rules,
      'no-undef': 'off',
      'no-shadow-restricted-names': ['error', { reportGlobalThis: false }],
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
    },
  },
  {
    // The build, cloud and verification scripts and the runner's assets run on Node.js.
    files: ['**/*.mjs', '**/*.cjs'],
    ignores: ['plugins/**'],
    languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: NODE_GLOBALS },
    rules: NODE_SCRIPT_RULES,
  },
  {
    files: ['**/*.cjs'],
    // Flat config merges globals, so only the CommonJS names are added here.
    languageOptions: {
      sourceType: 'commonjs',
      globals: { require: 'readonly', module: 'writable', exports: 'writable' },
    },
  },
  {
    // The setup plugin's helper runs on the operator's Node.js with its standard library only.
    files: ['plugins/**/*.mjs'],
    languageOptions: {
      ecmaVersion: 'latest',
      sourceType: 'module',
      globals: Object.fromEntries(
        ['process', 'console', 'Buffer', 'URL', 'fetch', 'setTimeout', 'clearTimeout', 'Response'].map(
          (name) => [name, 'readonly']
        )
      ),
    },
    rules: NODE_SCRIPT_RULES,
  },
  ...vue.configs['flat/recommended'],
  {
    files: ['**/*.vue'],
    languageOptions: { parser: vueParser, parserOptions: { parser: tsParser } },
    rules: { 'vue/multi-word-component-names': 'off' },
  },
  {
    // The console renders untrusted content (tickets, repository files, model output) as text, never as markup.
    files: ['packages/web/src/**/*.ts', 'packages/web/src/**/*.vue'],
    rules: { 'vue/no-v-html': 'error', 'no-restricted-properties': ['error', ...MARKUP] },
  },
  {
    // Components render state and emit intent; the console client (console.ts) and composables own HTTP access.
    files: ['packages/web/src/**/*.vue'],
    rules: {
      'no-restricted-globals': [
        'error',
        ...['fetch', 'XMLHttpRequest', 'EventSource', 'WebSocket'].map((name) => ({
          name,
          message: REQUESTS,
        })),
      ],
      // A later block replaces a rule's options, so the components' list repeats the markup one.
      'no-restricted-properties': [
        'error',
        ...MARKUP,
        ...['window', 'globalThis', 'navigator'].flatMap((object) =>
          ['fetch', 'sendBeacon'].map((property) => ({ object, property, message: REQUESTS }))
        ),
      ],
    },
  },
  prettier,
]
