# User documentation

[README.md](../../README.md) introduces rozi. Everything in [docs/](../../docs/) is site source.
Keep maintainer guides, design rationale, benchmarks and developer flags in [dev/](../../dev/).
The site deploys from a release tag. Document features with the change, without version banners.

## Write for the task

- Describe current behavior. Leave history and migration steps to release notes. For a removed
  key, put an actionable error and its current fix in [troubleshooting](../../docs/troubleshooting.md).
- Add only what changes a user's actions or expectations. A small behavior change usually needs
  one edited sentence. Skip polish, obvious controls, internals and exhaustive edge cases. Give
  a limit only if users can hit it and need the number.
- A setting gets one reference row with effect, type, default and range. Add separate prose only
  if needed to use it. Follow the [config checklist](config-actions.md#bindings-and-settings).
- Give each fact one home. Link to it elsewhere. Edit the existing section and cut repetition.
  Open a page with one to three sentences, then common tasks, options and exceptions. Use
  sentence-case headings, numbered procedures and tables for reference facts.
- Write rozi in lowercase, `rozi` for the command, “temporary session” in prose and `ephemeral`
  for a literal value. Explain terms or link to [core concepts](../../docs/core-concepts.md).
  Use a spaced em dash for a sentence break.
- Follow [key notation](../../docs/keybindings.md#key-notation). Write `Ctrl+A`, then `s` on
  first use. Later mentions can say “the `s` command key”.

## Pages and links

Keep pages flat. Register a new page in [the sidebar](../../docs/.vitepress/config.ts) and
[the GitHub guide list](../../docs/index.md). Add new capabilities to [overview](../../docs/overview.md).
Write repository links for GitHub. [VitePress](../../docs/.vitepress/README.md) rewrites them.
After changing site content or links run `npm run docs:build` from `docs/` (`npm ci` for setup).

## Screenshots

Regenerate affected scenes with [tools/docs-captures](../../tools/docs-captures/README.md).
Use only its isolated outputs in `docs/assets/captures/`. Never hand-edit captures.

```html
<CaptureGallery title="Themes">
<img src="./assets/captures/theme-nord.webp" alt="The workspace in Nord" data-label="nord" data-caption="The Nord theme." data-code='[theme]\nname = "nord"'>
</CaptureGallery>
```

Keep tags on adjacent lines for GitHub. Give each image descriptive alt text, a tab or step
label, a one-sentence caption and optional TOML with literal `\n` breaks. Use default tabs for
variants or `mode="steps"` for a flow. Use `ClipGallery` for the tool's release-build MP4s.
Hand-write single-purpose SVGs under `docs/assets/diagrams/` with descriptive alt text, monospace
labels, a dark rounded background and colors from [the site palette](../../docs/.vitepress/theme/style.css).
