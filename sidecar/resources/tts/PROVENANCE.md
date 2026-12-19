# Hyperia Kokoro TTS Lexicons

## 1. Base G2P (`loqui-g2p` 0.4.0)

Hyperia uses `loqui-g2p = "=0.4.0"` (MIT-licensed, `unsafe_code = "forbid"`, zero GPL `espeak-ng`). It reproduces the Misaki `0.9.4` English pipeline (US & GB gold/silver lexicons, distilled spaCy tokenizer + POS tagger, heteronyms, morphology, stress, and number rules) and replaces `espeak-ng` with an embedded character-level neural OOV fallback (`OovFallback::Neural`, ~3 MB per dialect) so unseen English words, names, and slang pronounce naturally as words instead of spelling letter-by-letter.

## 2. Kokoro-Dev Developer Lexicon (`kokoro-dev/Kokoro-Dev.tsv`)

`sidecar/resources/tts/kokoro-dev/Kokoro-Dev.tsv` provides **30,831 validated Kokoro v1.0 US-English keys** across 18 technical categories (Hyperia tab/pane name dictionaries, Hyperia & ecosystem identifiers, PowerShell cmdlets/variables, Bash/POSIX/GNU utilities, Git, languages/build tools, Docker/Kubernetes, AWS/GCP/Azure, Terraform/Ansible/CI-CD, networking/security, databases, AI models/speech, paths/formats, observability/errors, acronyms/initialisms, hardware/OS, and numbers/units/time).

- Single alphabetic words absent from Misaki `golds` (plus lowercase fallbacks for Title-Case entries) merge into `g2p.lexicon.golds` without clobbering Misaki's POS-tagged English heteronyms (`record`, `read`, `present`, etc.).
- Compound identifiers, multi-word technical phrases (`Get-ChildItem`, `$env:PATH`, `#!/bin/bash`, `.NET Core`, `1 GB`, `Amazon CloudFront`), and explicit multi-character shell operators (`!=`, `&&`, `||`, `$?`, `../`) are matched by a fast case-sensitive longest-match pre-scanner before prose normalization, while normal prose punctuation (`!`, `?`, `.`, `,`) remains prosodic.
- Provenance and third-party license notices are archived in `kokoro-dev/SOURCES.md` and `kokoro-dev/notices/`.

## 3. First-Party Hyperia Lexicon (`hyperia_lexicon.json`)

`sidecar/resources/tts/hyperia_lexicon.json` layers explicit Hyperia brand and pronunciation preferences on top of `Kokoro-Dev.tsv` (`Hyperia`, `Lume`, `pwsh`, `kubectl`, `JSON`, `YAML`, etc.).

## 4. User Runtime Overrides (`~/.hyperia/kokoro/custom_lexicon.json`)

Users can add or override any single word or compound/multi-word term at runtime without rebuilding by creating `~/.hyperia/kokoro/custom_lexicon.json` as a flat JSON map of `"term": "<Kokoro VOCAB_V10 phones>"`. Keys starting with `_` are ignored; entries with invalid Kokoro phones are logged and skipped without interrupting TTS.
