# Core Boundaries

The server is Rust (`server/`); this package keeps only the canonical record types and the zod schemas `bun run contracts` generates contract documents from (`model.ts` is the store contract's source; every exported `*Schema` is a shared schema of the runtime contract). Removing or changing a schema or record type changes the generated contracts and the Rust types: run `bun run contracts` and keep `bun run server:verify` passing. Do not add server rules here; they belong in the server's domain crates.
