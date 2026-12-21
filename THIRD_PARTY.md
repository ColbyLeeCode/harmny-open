# Third-party software

The MIT license in this repository covers original Harmny work. Third-party components retain their respective licenses.

[Cargo.lock](Cargo.lock) records resolved versions. The [dependency inventory](docs/dependencies.md) lists package metadata. Some packages are only used for development or on particular platforms.

The desktop client uses [Iced](https://github.com/iced-rs/iced), [CPAL](https://github.com/RustAudio/cpal), [Opus](https://opus-codec.org/) via the Rust opus bindings, and [str0m](https://github.com/algesten/str0m). Native libraries may have their own notices, including [the Opus license](https://opus-codec.org/license/).

Before distributing compiled binaries, review the licenses and include required notices for the packages and native libraries actually shipped. The inventory alone is not a binary distribution notice bundle.

## Dependency review

The cross-platform inventory includes 696 external packages. Review the MPL-2.0 entry for `option-ext` and the alternative license choices for `r-efi` and `self_cell` when preparing a distribution. Check bundled native code separately.

The December 2026 local Cargo audit reported zero vulnerability matches on this lockfile. It also flagged the following packages. Rerun the audit before release because the database changes over time.

- Soundness warning for [lru 0.16.3](https://rustsec.org/advisories/RUSTSEC-2026-0253.html). The package is locked. A reverse dependency check with `cargo tree --locked --target all -i lru` printed no active path with the workspace defaults. Recheck feature selections before packaging.
- Unmaintained packages include `audiopus_sys`, `paste`, `pin-utils`, `ttf-parser`, `zbus_names`, `zvariant` and `zvariant_derive`. Prioritize the native Opus binding and review replacements or upstream updates.

These checks cover dependency metadata and published advisories. The application still needs independent review.
