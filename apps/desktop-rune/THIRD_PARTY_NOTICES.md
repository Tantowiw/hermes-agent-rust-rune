# Third-party notices

The Hermes Rune client is MIT-licensed. It builds on, and in release builds bundles, the
following third-party work. Add an entry here whenever code, fonts or assets are ported or
bundled (plan §7, licensing).

| Component | Use | License | Notices |
|---|---|---|---|
| [Rune](https://github.com/anomalyco/rune) (`rune`, `rune-kit` and their crates), pinned rev `fe4f29d` | UI framework, linked | MIT, © Anomaly | Rune's own `THIRD_PARTY_NOTICES.md` at that rev lists the fonts and assets it bundles (for example Inter through the `embedded-fonts` feature) |
| Hermes Agent desktop app (`apps/desktop`, including `src/plugins/hermes-bots`) | Behaviour reference; logic ported in later phases | MIT, © Nous Research | Keep attribution in files that port code |

Planned, not yet included:

| Component | Phase | License |
|---|---|---|
| blobatar 2.7.0 (bot avatar faces, ported to Rust) | Fase 3 | MIT |
| Pet sprites from the petdex gallery (shown via `pet.thumb`) | Fase 3 | per pet; check before bundling any |

Rust crate dependencies keep their own licenses; `cargo about` or a similar report will be added
before the first release build.
