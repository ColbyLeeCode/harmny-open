# Audio crate test organization

## Where tests live

### Integration tests — `tests/` (crate root)

- **`tests/voice_pipeline_tests.rs`** — Exercises the public API of the crate (as if using `rip_audio` from another crate). Use for end-to-end or multi-module behavior that only needs the public API.
- Any new integration test file goes in **`tests/<name>.rs`**. Each file is compiled as a separate crate; only `pub` items are visible.

### Unit tests — `src/tests/`

All unit tests for the audio crate live under **`src/tests/`**. This keeps test code in one place and out of production source files.

| File | Covers |
|------|--------|
| `src/tests/mod.rs` | Declares test modules (with `#[cfg(test)]`). Add new modules here when you add a new `*_tests.rs` file. |
| `src/tests/codec.rs` | Opus encode/decode, frame size, roundtrip. |
| `src/tests/utils.rs` | `block_rms`, `block_coherence`. |
| `src/tests/devices.rs` | Device enumeration, watcher, default names, availability. |
| `src/tests/dsp_agc.rs` | Automatic gain control (AGC). |
| `src/tests/dsp.rs` | DSP pipeline, reference ring buffer, AEC (when present). |
| `src/tests/dsp_noise_suppressor.rs` | Noise suppressor (when present). |

Unit tests run inside the crate, so they can use **`pub(crate)`** types and functions (e.g. `crate::dsp::AutomaticGainControl`, `crate::devices::list_input_names`).

**Note:** `lib.rs` must include `#[cfg(test)] mod tests;` so the `src/tests/` tree is compiled.

---

## Guidelines for new tests

1. **New unit test**
   Add it to the right file under **`src/tests/`** (e.g. `codec.rs`, `dsp_agc.rs`). If the feature doesn’t have a test file yet, add `src/tests/<module>_tests.rs` and declare it in **`src/tests/mod.rs`**:
   ```rust
   #[cfg(test)]
   mod <module>_tests;  // or a short name like dsp_agc
   ```

2. **New integration test**
   Add it in **`tests/`**, either in `voice_pipeline_tests.rs` or in a new file (e.g. `tests/capture_tests.rs`). New files are automatic; no need to register them.

3. **Do not** add `#[cfg(test)] mod tests { ... }` (or `mod foo_tests`) inside production source files (`src/*.rs` except `src/tests/*.rs`). All test code lives under `src/tests/` or `tests/`.

4. **Imports in `src/tests/`**
   Use the crate root: `crate::codec::*`, `crate::dsp::*`, `crate::utils::*`, etc. For `pub(crate)` items (e.g. AGC, device list helpers), use `crate::dsp::AutomaticGainControl`, `crate::devices::list_input_names`, etc.

---

## Running tests

```bash
cargo test -p rip-audio
```

- Unit tests (from `src/tests/` and any remaining inline test modules) run as the library’s test binary.
- Integration tests in `tests/*.rs` run as separate test binaries.
