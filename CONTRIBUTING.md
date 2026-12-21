# Contributing

Use stable Rust and a short checkout path on Windows. Keep changes focused and add a regression test for any bug fix. Describe platform-specific behavior and any manual voice tests in your pull request.

```sh
cargo fmt --all
cargo clippy --locked --workspace --all-targets
cargo test --locked --workspace
```

Use test profiles, synthetic audio and example addresses. Keep session data and secrets out of patches and screenshots. Check the author email in your Git configuration before committing. For sensitive findings, follow [SECURITY.md](SECURITY.md).
