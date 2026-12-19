# Hyperia Kokoro TTS Lexicons

## Base G2P (`misaki-rs` 0.12.0)

Hyperia uses `misaki-rs = "=0.12.0"` (`default-features = false, features = ["silver", "gb"]`, MIT-licensed, no GPL `espeak-ng`). Version `0.12.0` embeds Misaki `0.9.4`-compatible US/GB gold and silver lexicons directly in the crate and matches all 15 reference sentences in `plan/tts-quality/g2p_vectors.json` without any runtime Hugging Face download.

## First-Party Hyperia Lexicon (`hyperia_lexicon.json`)

`sidecar/resources/tts/hyperia_lexicon.json` is Hyperia's own hand-authored Kokoro `VOCAB_V10` pronunciation overlay merged into `g2p.lexicon.golds` at startup. It covers:

- All 33 Hyperia tab/pane generator words (`lib/reducers/sessions.ts` + `unique-names-generator`) that are absent from Misaki 0.9.4 (`vicuna`, `xerinae`, `broccoli`, `polka-dot`, `tyrannosaurus`, `taskforce`, `codename`, etc.).
- Hyperia ecosystem names (`Hyperia`, `Lume`, `Kokoro`, `Misaki`, `Ferricula`, `Maximus`, `Shivvr`, `Hertz`, etc.).
- Common terminal, PowerShell, Bash, Git, container, cloud, networking, database, and AI terms (`pwsh`, `kubectl`, `JSON`, `YAML`, `TOML`, `SQL`, `ONNX`, `WSL`, etc.).

## User Runtime Overrides (`~/.hyperia/kokoro/custom_lexicon.json`)

Users can add new words or override any embedded word at runtime without rebuilding by creating `~/.hyperia/kokoro/custom_lexicon.json` as a flat JSON map of `"word": "<Kokoro VOCAB_V10 phones>"`. Keys starting with `_` are ignored; entries with invalid Kokoro phones are logged and skipped without interrupting TTS.
