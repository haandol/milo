// Package improvement holds Milo's pure rules for improving the factory: when a project's scheduled pattern
// review is due, and whether a later iteration keeps the observable criteria an earlier one required.
//
// Schedule times are computed as the TypeScript server computes them with Intl, from the time zone's offsets:
// the zone is read as the pattern schedule contract's timeZone rule reads it, from the system's time zone
// database or the one embedded in the binary.
package improvement
