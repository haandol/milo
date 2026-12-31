import js from '@eslint/js'
import tsParser from '@typescript-eslint/parser'
import ts from '@typescript-eslint/eslint-plugin'
import prettier from 'eslint-config-prettier'

// The globals of Bun's Node.js interface, beyond the language's own.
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
    'WebAssembly',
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

const NODE_SCRIPT_RULES = {
  ...js.configs.recommended.rules,
  'no-unused-vars': ['error', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
}

export default [
  {
    ignores: ['**/dist/**', '**/node_modules/**', '**/.local/**', '**/cdk.out/**', '**/cdk.out.ci/**'],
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
    // The build, cloud and verification scripts and the runner's assets use Node.js's interface.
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
    // The setup plugin's helper runs on the operator's Bun with its standard library only.
    files: ['plugins/**/*.mjs'],
    languageOptions: {
      ecmaVersion: 'latest',
      sourceType: 'module',
      globals: Object.fromEntries(
        [
          ...['process', 'console', 'Buffer', 'URL', 'fetch', 'setTimeout', 'clearTimeout', 'Response'],
          'WebAssembly',
        ].map((name) => [name, 'readonly'])
      ),
    },
    rules: NODE_SCRIPT_RULES,
  },
  prettier,
]
