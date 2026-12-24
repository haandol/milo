// Package factory holds the rules of a project's factory definition: the MILO.md file (and the factory loop's
// .milo/factory/MILO.md) a project keeps in its own repository, YAML front matter for settings and a Markdown
// body that is the work prompt template. It is untrusted repository input.
//
// Parse judges a definition exactly as the TypeScript server does: the front matter split (a leading BOM and
// CRLF line ends), the body bound in UTF-16 code units, the YAML the `yaml` package reads (one document, YAML
// 1.2's core schema, no repeated key, no alias of a node holding a scalar), the Symphony keys and unknown keys
// it ignores and the Symphony numbers it moves into range, and the definition schema's problems in zod's
// wording and order. FactoryDefinitionParts splits a valid definition into the operational settings applied
// without adoption and the settings a profile candidate carries over the active profile's. ReadYAML reads any
// YAML text as the `yaml` package's parse does, with the definition parser's options or parse's defaults.
package factory
