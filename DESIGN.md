# Milo Console Design

## Work Areas

Keep the selected project visible while moving between five areas: projects and baselines, requests and decisions, runs and pull requests, automation policies, and the read-only factory dashboard. A project change clears the previous project's transient selections. Preserve unsaved input after an error and attach approval actions to the exact displayed revision.

## Visual Language

Use a warm off-white canvas, white content panels, dark navy text, and restrained teal accents. Use system fonts with Korean fallbacks. Keep primary actions near their inputs; reserve destructive styling for pause, cancellation, revocation, and rejection. Use compact data tables for comparisons and readable prose for evidence.

## State and Accessibility

Always display a text label for status. Distinguish unknown, waiting, failed, cancelled, and completed outcomes. A metric that cannot be read shows "Unknown" with its reason, never zero. Canvas states carry a text label and a mark, never color alone. Show development checks, external CI, policy classification, and merge readiness separately. An automatic label is never presented as approval to merge.

Use semantic headings, labelled controls, native buttons, visible focus, keyboard-operable navigation, and live status announcements. Long diffs and tables scroll inside labelled regions. At narrow widths, stack panels without hiding actions. Confirmations show the project, exact revision, and effect.

## Language

The console speaks Korean and English ([ADR](docs/adr/platform/console-language/0001-console-language.md)). Every fixed text exists in both and states the same facts, values, and conditions; neither language shows less. Write the same plain, short sentences in both, and use the same English word for the same Korean term everywhere. Text that people or agents wrote stays as written. English is longer: let labels and buttons wrap instead of cutting them off. Offer the language choice before and after sign-in, each language under its own name.

## Components

Components render data and emit user intent. API calls live in the client/composables. Never render untrusted HTML, raw provider errors, secrets, or model reasoning. Display Markdown evidence as text unless a sanitizing renderer is explicitly introduced and tested.
