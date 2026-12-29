# DRONE

An open source coding agent for your terminal, written in Rust. It reads your project, edits files and runs
commands, and asks you first. It runs on **Linux and Windows**, and you **bring your own key**: Claude, OpenAI,
OpenRouter, DeepSeek, Gemini, Groq, Mistral, xAI, a local model, or any service that speaks their protocols.
Your code and key go straight to the provider you choose; there is no DRONE server and no telemetry.

## Install

**Linux** (x86-64 and ARM64)

```bash
curl -fsSL https://raw.githubusercontent.com/duaomak-hub/DRONE-cli/main/install.sh | sh
```

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/duaomak-hub/DRONE-cli/main/install.ps1 | iex
```

**From source**, with [Rust](https://rustup.rs) 1.94.1 or later and a C compiler

```bash
cargo install --locked --git https://github.com/duaomak-hub/DRONE-cli drone-cli
```

The installers check the download against the release's checksums. When there is no release for your system, they
build from source if you have Rust. The Drone CI client is also called `drone`; if you use both, rename one.

## Start

```bash
cd your-project
drone
```

The first time, DRONE asks for a provider and a key. You can also set the key as an environment variable, or run
`drone login <provider>`.

```bash
drone "add tests for the parser"         # start with a message
drone -c                                 # continue the last conversation here
drone -p "explain this project"          # answer once and exit, for scripts
git diff | drone -p "review this"        # read from a pipe
drone -P deepseek                        # another provider, just this once
drone use openrouter some/model          # change the default
drone models groq                        # list a provider's models
```

## Providers

| Name | Environment variable | Default model |
|---|---|---|
| `anthropic` | `ANTHROPIC_API_KEY` | `claude-opus-5-6` |
| `openai` | `OPENAI_API_KEY` | `gpt-6.3-astra` |
| `openrouter` | `OPENROUTER_API_KEY` | `anthropic/claude-opus-5.6` |
| `deepseek` | `DEEPSEEK_API_KEY` | `deepseek-v4-pro` |
| `gemini` | `GEMINI_API_KEY` | choose one |
| `groq` | `GROQ_API_KEY` | choose one |
| `mistral` | `MISTRAL_API_KEY` | choose one |
| `xai` | `XAI_API_KEY` | choose one |
| `ollama`, `lmstudio` | none, they run on your computer | choose one |

The model has to support tool calling. For Claude you can also sign in with `ant auth login`
([the ant CLI](https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart)) instead of using a key.
When a recent Claude model declines a request, DRONE lets Anthropic answer it with another Claude model and says so.

Keys from `drone login` are stored as plain text in `keys.toml` next to the config file, readable only by your
user on Linux. Environment variables win over stored keys.

## What it may do

| Mode | Read the project | Edit files in it | Run commands |
|---|---|---|---|
| `plan` | yes | no | no |
| `ask` (default) | yes | asks | asks |
| `edit` | yes | yes | asks |
| `full` | yes | yes | yes |

Set it with `drone --mode edit` or `/mode edit`. Except in `full`, DRONE also asks before it touches anything outside
the project or inside `.git`. With `-p` nobody can answer, so what needs approval is refused.

An approved command runs with all of your rights: **there is no sandbox**. Use `full` only in a container or virtual
machine that you can afford to lose.

## Inside a conversation

`/model`, `/models`, `/provider`, `/mode`, `/compact`, `/clear`, `/usage`, `/help`, `/exit`; Tab completes them. Ctrl+C stops the model or
the running command. When DRONE asks for approval, you can also type what it should do instead.

You can change provider in the middle of a conversation: the new model gets a transcript of it. Long conversations are
summarized automatically.

Put instructions for the project in `DRONE.md`, `AGENTS.md` or `CLAUDE.md`; the first one found is used.

## Configuration

`drone config` prints where the file is: `~/.config/drone/config.toml` on Linux, `%APPDATA%\drone\config.toml` on
Windows. Everything is optional.

```toml
provider = "anthropic"
model = "claude-opus-5-6"
mode = "ask"                    # plan, ask, edit or full
effort = "high"                 # how hard to think, if the model supports it
max_tokens = 64000              # the longest reply
max_steps = 200                 # the most model calls for one message
auto_compact_tokens = 150000    # summarize above this; lower it for models with less context
shell = "pwsh"                  # sh, bash, zsh, powershell, pwsh or cmd

[providers.ollama]
model = "your-model"

[providers.company]             # any OpenAI-compatible service
base_url = "https://llm.example.com/v1"
api_key_env = "COMPANY_KEY"
model = "their-model"

[providers.gateway]             # any Anthropic-compatible service
kind = "anthropic"
base_url = "https://claude.example.com"
api_key_env = "GATEWAY_KEY"
model = "claude-opus-5-6"
```

DRONE never reads settings from the project itself, so a repository can not redirect your key.

## Develop

```bash
cargo test
```

`src/agent.rs` is the loop, `src/tools.rs` what the model can do, `src/provider/` the two protocols. The tests run the
real program against a local server, so they need no key. To publish a release, push a tag such as `v0.1.0`.

## License

[MIT](LICENSE)
