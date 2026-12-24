# Core Boundaries

The server is Go (`server/`); this package keeps only what TypeScript still reads: the canonical record types and the few display rules the console (`packages/web`) uses, and the zod schemas `pnpm contracts` generates contract documents from (`model.ts` is the store contract's source; every exported `*Schema` is a shared schema of the runtime contract). Removing or changing a schema or record type changes the generated contracts and the Go types: run `pnpm contracts` and keep `pnpm server:verify` passing. Do not add server rules here; they belong in the Go domain packages.
