# grasp

Rust CLI and library (`grasp-core` + `grasp-cli`, binary `grasp`) for semantic code retrieval backed by a System 1 or OpenAI-compatible decision model.

## Architecture

- `crates/grasp-core`: retrieval engine (hybrid BM25 + Tree-sitter symbol/import discovery, two-pass declaration selection, SHA-256 answer-only cache, JSONL tracing & offline replay), `DecisionBackend` trait with `SystemOneHttpBackend` (`/v1/systemone` or custom route templates) and `OpenAiChatBackend` (`/v1/chat/completions` in batched `json` or calibrated `logprobs` mode), and provider preset registry (`presets.rs`).
- `crates/grasp-cli`: `clap` CLI (`grasp`, `auth`, `profiles`, `doctor`, `files`, `cache`, `skill`).
- `skills/grasp/SKILL.md`: embedded coding-agent skill installed via `grasp skill`.

## Security & Hygiene

- Never print, log, or commit API keys, bearer tokens, or private endpoints.
- Keep `grasp` provider-neutral: private or org-specific endpoints belong in `~/.config/grasp/config.toml` or `~/.config/grasp/providers.toml`, never hardcoded in source or tests.

## Build & Verification

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p grasp-cli -- --help
cargo run -p grasp-cli -- files .
```
