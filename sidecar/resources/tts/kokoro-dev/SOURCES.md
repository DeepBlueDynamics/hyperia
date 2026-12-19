# Vocabulary sources

## Hyperia and related projects

The five Hyperia dictionaries use the [session reducer](https://github.com/DeepBlueDynamics/hyperia/blob/main/lib/reducers/sessions.ts) at Git blob 99952557bec107689555991b7c66e85ea16273eb and the [unique-names-generator 4.7.1 package](https://www.npmjs.com/package/unique-names-generator/v/4.7.1) named in its package.json. Pane words use the capitalized UI form. Tab suffixes omit trailing emoji. License notices accompany the dictionaries.

Developer identifiers come from Hyperia's [MCP catalog](https://github.com/DeepBlueDynamics/hyperia/blob/main/docs/mcp-tools.md), [configuration](https://github.com/DeepBlueDynamics/hyperia/blob/main/docs/configuration.md), [architecture](https://github.com/DeepBlueDynamics/hyperia/blob/main/docs/architecture.md) and project documentation. Other examples draw on [Nemesis8](https://github.com/DeepBlueDynamics/nemesis8), [Lume](https://github.com/DeepBlueDynamics/lume), [GrubCrawler](https://github.com/DeepBlueDynamics/grubcrawler), [Hertz](https://github.com/DeepBlueDynamics/hertz), and project names supplied in the working context. Some entries are spoken phrases, product shorthand or example invocations. Inclusion makes no claim of current CLI support.

## Pronunciation and sound

Custom US readings combine domain overrides, identifier splitting, number and symbol rules, A–Z letter names, and [Misaki 0.9.4](https://pypi.org/project/misaki/0.9.4/) US gold and silver dictionary lookups. The last resort for unfamiliar words is Misaki's eSpeak NG fallback, with espeakng-loader 0.2.4 and phonemizer-fork 3.3.2. Number words use num2words 0.5.14. Phones have been adapted to a restricted English alphabet for this application. The model vocabulary comes from [kokoro-onnx 0.6.1](https://pypi.org/project/kokoro-onnx/0.6.1/) and was checked against [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M/blob/main/config.json). The audio is synthesized with [Kokoro-82M v1.0 ONNX](https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX), model_quantized.onnx and af_heart.bin, using ONNX Runtime 1.32.0 on CPU. The model and voice weights are not included.

## Acronyms, numbers, abbreviations and units

The pronunciation groups and sample numbers, dates, versions, paths and hashes are editorial test cases. The UUID and hash strings are examples. No user credentials or live token values are needed.

## PowerShell

The PowerShell list uses command and module names, parameter headings, verbs, noun components, variables, help topic names, type accelerators and PSReadLine function names from these Microsoft-maintained sources.

- [PowerShell-Docs](https://github.com/MicrosoftDocs/PowerShell-Docs/tree/main/reference) covers Windows PowerShell 5.1 and PowerShell 7.6.
- [PowerShell-Docs-PSGet](https://github.com/MicrosoftDocs/PowerShell-Docs-PSGet/tree/main/powershell-gallery) covers PowerShellGet, PackageManagement and PSResourceGet.
- [PowerShell-Docs-Modules](https://github.com/MicrosoftDocs/PowerShell-Docs-Modules/tree/main/reference/ps-modules) covers ScriptAnalyzer, SecretManagement, SecretStore, Crescendo, PlatyPS and AIShell.
- [PowerShell initial session state](https://github.com/PowerShell/PowerShell/blob/master/src/System.Management.Automation/engine/InitialSessionState.cs) supplies alias names, including platform-specific ones.

Additional entries cover pipeline terminology, operators, provider drives, profiles and Pester. Commands and aliases can depend on the release, platform or installed module. Pronunciation hints use common US developer readings and spell out many short aliases. These choices can vary by speaker or context.

## Shells, CLI tools and Git

Categories 03, 05, 06 combine curated developer vocabulary with public identifiers from installed utilities. Local extraction used Bash 5.2.37 builtins, keywords, options, clean-environment variables and Readline binding names, Zsh 5.9 builtins, options, clean-environment parameter names and tmux completion names, Python's signal constants and the system sysexits.h header. CLI options came from local help output for coreutils, findutils, binutils, grep, sed, tar, curl, wget, jq, systemd and other installed utilities. VCS entries include Git 2.56.1 command and configuration listings, selected command help, hook template names, and GitHub CLI 2.46.0 reference headings and flags. Added common commands, literal syntax, representative exit codes, terminal shortcuts and paths, product names, project conventions, and developer phrases by hand. Names and flags vary by platform and version. These are strings for speech testing, not instructions to execute. Pronunciation hints are suggested US English readings; command expansions and acronyms vary by speaker.

## 07 · Languages, frameworks, runtimes, tools and code identifiers

The names include selections from the locally installed Pygments 2.21 lexer registry, reserved words and built-ins, Python standard library modules and installed package metadata, and public npm package directory names. Manually curated additions cover other languages, programming concepts, libraries, compilers, editors, package managers and developer tools. Both historical and current terms are represented. Case variants can denote different code symbols or package names.

## 14 · File names, extensions, paths and formats

Filename examples include literal extensions and names from Pygments and the local GtkSourceView 4 language definitions. Additional entries cover project conventions, configuration and lock files, typical Unix and Windows paths, suffixes for binary assets, and serialization formats. Paths are example strings, independent of local user files or credentials.

The supplemental reading hints use suggested English pronunciations. These vary by community and should be listened to before adopting them as personal preferences. In particular, the suggested readings of SQL-based names, Rust punctuation and source file extensions are editorial choices.

## 08–10 · Containers, cloud and deployment

These entries combine developer vocabulary selected by hand with identifiers from the following versioned Python distribution archives. Only metadata, names and schema keys were extracted. The vocabulary includes older names and aliases, provider-specific terminology, command fragments and representative examples. It is not a current support matrix or a list of executable commands.

- **08** includes Kubernetes resource and model names without generated version prefixes, plus manifest field names from [kubernetes 37.0.3](https://pypi.org/project/kubernetes/37.0.3/) and schema keys from [docker-compose 1.29.2](https://pypi.org/project/docker-compose/1.29.2/).
- **09** includes service names, service IDs and standard, China and GovCloud region IDs from [botocore 1.45.5](https://pypi.org/project/botocore/1.45.5/), selected API names from [google-api-python-client 2.204.1](https://pypi.org/project/google-api-python-client/2.204.1/) discovery documents and selected command groups from [azure-cli 2.94.1](https://pypi.org/project/azure-cli/2.94.1/). Environment variable names contain no credential values.
- **10** includes built-in module names from [ansible-core 2.21.7](https://pypi.org/project/ansible-core/2.21.7/) and selected module-qualified resource types from [pulumi-aws 7.58.0](https://pypi.org/project/pulumi-aws/7.58.0/).
- Pronunciation hints are suggested English readings. Community preferences vary, especially for names such as kubectl, K8s, IAM, QEMU and provider acronyms.

## Networking, diagnostics and platforms

- 11 combines curated protocol, authentication, networking and security terms with the host's Debian /etc/protocols and /etc/services, Python 3.12 socket and ssl identifiers, and aiohttp.hdrs HTTP methods and field names.
- 15 combines curated monitoring, incident and failure vocabulary with Python 3.12 http.HTTPStatus numbers and phrases, Linux errno names and local English strerror messages, signal names, syslog and logging constants, and exception classes from Python, HTTPX and httpcore. Some status labels are older aliases. HTTP 499 and 52x are examples of vendor codes.
- 17 combines curated hardware, software, OS, graphics and audio terms with installed ALSA card profile names, Linux DRM driver stems and installed GNU target triples.

The lists include historical and platform-specific identifiers. Capitalization and punctuation can distinguish literal input forms. Spoken hints are editorial US English defaults, not a vendor pronunciation guide. Some identifiers have multiple readings, including JWT, CSRF, OOM and signal or errno shorthand. Some are expanded for intelligibility.

## 12. Databases, storage, search, caches and messaging

Curated names, commands and short phrases, augmented with identifiers inspected in the installed SQLite 3.55.0 runtime (function_list, pragma_list, module_list and selected Python sqlite3 error constants) and PostgreSQL keywords and types from Pygments 2.21.0. Includes older products and legacy spellings. SQL is often read both as “sequel” and as individual letters.

## 13. AI, machine learning, agent tools and speech

Curated model names, runtime flags, quantization formats, model files, speech tools and concepts, plus public names from the installed scikit-learn 1.8.0 estimators and selected functions and MCP Python SDK 1.29.0 types and method identifiers. Includes examples from the user's stack. Model names and voice IDs are vocabulary examples, with no guarantee of availability in a particular installation.

Suggested English pronunciations are editorial defaults for speech synthesis. Product names, command abbreviations and acronyms can vary by speaker and context.
