//! DRONE: a bring-your-own-key coding agent for the terminal.

mod agent;
mod config;
mod history;
mod input;
mod markdown;
mod provider;
mod shell;
mod tools;
mod ui;

use std::io::{IsTerminal, Read};
use std::process::ExitCode;

use anstream::{eprintln, println};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use rustyline::error::ReadlineError;

use agent::{Agent, Outcome};
use input::Editor;
use config::{Config, Mode, Provider};
use provider::{Backend, Settings};
use shell::Shell;
use tools::Workspace;
use ui::{BOLD, CYAN, DIM, RESET};

#[derive(Parser)]
#[command(name = "drone", version, about = "An open source, bring-your-own-key coding agent for your terminal")]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Start with this message
    prompt: Option<String>,

    /// Answer once and exit. Reads the message from standard input if none is given
    #[arg(short, long)]
    print: bool,

    /// Continue the latest conversation in this directory
    #[arg(short = 'c', long = "continue")]
    resume: bool,

    /// The provider, such as anthropic, openai, openrouter or deepseek
    #[arg(short = 'P', long)]
    provider: Option<String>,

    /// The model ID
    #[arg(short, long)]
    model: Option<String>,

    /// What DRONE may do without asking
    #[arg(long, value_enum)]
    mode: Option<Mode>,

    /// How hard the model should think, such as low, medium or high
    #[arg(long)]
    effort: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Save an API key
    Login { provider: Option<String> },
    /// Remove a saved API key
    Logout { provider: String },
    /// Choose the default provider and model
    Use { provider: String, model: Option<String> },
    /// List the models of a provider
    Models { provider: Option<String> },
    /// List the providers and whether they have a key
    Providers,
    /// Show where the config file is
    Config,
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = run(Cli::parse()).await;
    let code = match result {
        Ok(code) => code,
        Err(e) => {
            ui::error(&format!("{e:#}"));
            1
        }
    };
    // Not a normal return: that would wait for a search that Ctrl+C has abandoned.
    std::process::exit(code)
}

async fn run(cli: Cli) -> Result<i32> {
    let config = Config::load()?;
    match cli.command {
        Some(Command::Login { provider }) => login(&config, provider).map(|_| 0),
        Some(Command::Logout { provider }) => {
            let found = config::remove_key(&provider)?;
            println!("{} for {provider}", if found { "Removed the key" } else { "There was no saved key" });
            Ok(0)
        }
        Some(Command::Use { provider, model }) => {
            let chosen = config.provider(&provider)?;
            let model = model.or(chosen.default_model);
            config::set_default(&provider, model.as_deref())?;
            match model {
                Some(model) => println!("Now using {model} from {provider}"),
                None => println!("Now using {provider}. Choose a model with `drone use {provider} <model>`"),
            }
            Ok(0)
        }
        Some(Command::Models { provider }) => {
            let provider = config.choose(provider.as_deref())?.context("no provider is set up; run `drone login`")?;
            check_key(&provider)?;
            for model in Backend::new(&provider)?.models().await? {
                println!("{}", ui::clean(&model));
            }
            Ok(0)
        }
        Some(Command::Providers) => {
            for name in config.provider_names() {
                let p = config.provider(&name)?;
                let state = match (&p.key, p.needs_key) {
                    (Some(_), _) => "ready".to_string(),
                    (None, false) => "no key needed".into(),
                    (None, true) => format!("no key (drone login {name}, or set {})", p.key_env),
                };
                println!("{name:<12} {DIM}{state}{RESET}");
            }
            Ok(0)
        }
        Some(Command::Config) => {
            println!("{}", config::config_path()?.display());
            Ok(0)
        }
        None => chat(cli, config).await,
    }
}

/// The Anthropic SDK can find other credentials by itself, so a missing key is not final there.
fn check_key(provider: &Provider) -> Result<()> {
    if provider.needs_key && provider.key.is_none() && provider.name != "anthropic" {
        bail!("there is no key for {0}. Run `drone login {0}` or set {1}", provider.name, provider.key_env);
    }
    Ok(())
}

fn login(config: &Config, name: Option<String>) -> Result<Provider> {
    let names: Vec<String> = config.provider_names();
    let name = match name {
        Some(name) => name,
        None if !agent::can_ask() => bail!("say which provider: drone login <{}>", names.join("|")),
        None => {
            for (i, name) in names.iter().enumerate() {
                let p = config.provider(name)?;
                let state = match (p.key.is_some(), p.needs_key) {
                    (true, _) => "has a key",
                    (false, true) => "",
                    (false, false) => "runs on your computer, no key",
                };
                eprintln!("  {CYAN}{:>2}{RESET}  {name:<12} {DIM}{state}{RESET}", i + 1);
            }
            eprintln!("\n  Provider, by number or name");
            let answer = input::editor()?.readline(&input::prompt("  › "))?;
            let answer = answer.trim();
            answer
                .parse::<usize>()
                .ok()
                .and_then(|n| names.get(n.checked_sub(1)?).cloned())
                .unwrap_or_else(|| answer.to_string())
        }
    };
    let mut provider = config.provider(&name)?;
    if provider.needs_key {
        let key = if std::io::stdin().is_terminal() {
            if !provider.key_url.is_empty() {
                eprintln!("Get a key at {}", provider.key_url);
            }
            rpassword::prompt_password(format!("API key for {name} (hidden): "))?
        } else {
            let mut key = String::new();
            std::io::stdin().read_line(&mut key)?;
            key
        };
        let key = key.trim();
        if key.is_empty() {
            bail!("no key was given");
        }
        if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("that does not look like a key");
        }
        config::save_key(&name, key)?;
        provider.key = Some(key.into());
        println!("Saved the key for {name}");
    } else {
        println!("{name} needs no key");
    }
    if config.provider.is_none() {
        config::set_default(&name, config.model.as_deref())?;
    }
    Ok(provider)
}

async fn chat(cli: Cli, config: Config) -> Result<i32> {
    let interactive = !cli.print && agent::can_ask();
    let provider = match config.choose(cli.provider.as_deref())? {
        Some(provider) => provider,
        None if interactive => {
            eprintln!("Welcome to {BOLD}DRONE{RESET}. Choose who runs your model; you bring the key.\n");
            login(&config, None)?
        }
        None => bail!("no provider is set up. Run `drone login`, or set a key such as ANTHROPIC_API_KEY"),
    };
    check_key(&provider)?;
    let settings = Settings {
        model: config.model_for(&provider, cli.model.as_deref())?,
        effort: cli.effort.or_else(|| config.effort.clone()),
        max_tokens: config.max_tokens,
    };
    let workspace = Workspace::new(Shell::new(config.shell.as_deref())?)?;
    let mode = cli.mode.or(config.mode).unwrap_or(Mode::Ask);
    let mut agent = Agent::new(provider, settings, mode, workspace)?;
    if let Some(steps) = config.max_steps {
        agent.max_steps = steps;
    }
    if let Some(tokens) = config.auto_compact_tokens {
        agent.auto_compact = tokens;
    }
    if cli.resume && !agent.resume()? {
        ui::note("There is no earlier conversation here, so this is a new one.");
    }

    if !interactive {
        let mut prompt = cli.prompt.unwrap_or_default();
        if !std::io::stdin().is_terminal() {
            let input = read_input(!prompt.trim().is_empty())?;
            if !input.trim().is_empty() {
                prompt = format!("{prompt}\n\n{input}").trim().into();
            }
        }
        if prompt.trim().is_empty() {
            bail!("there is no message. Try: drone -p \"explain this project\"");
        }
        return Ok(match agent.run(&prompt).await? {
            Outcome::Finished => 0,
            Outcome::Incomplete => 2,
            Outcome::Interrupted => 130,
        });
    }
    repl(agent, &config, cli.prompt).await?;
    Ok(0)
}

/// Reads all of standard input. A program that starts DRONE may leave its input open without ever
/// writing to it, so if the input is optional, silence at the start means that there is none.
fn read_input(optional: bool) -> Result<String> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        loop {
            let part = std::io::stdin().read(&mut buffer).map(|n| buffer[..n].to_vec());
            let last = !matches!(&part, Ok(part) if !part.is_empty());
            if send.send(part).is_err() || last {
                return;
            }
        }
    });
    let mut input = Vec::new();
    if optional {
        match receive.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(part) => input = part?,
            Err(_) => {
                ui::note("Nothing arrived on standard input, so it is ignored.");
                return Ok(String::new());
            }
        }
    }
    for part in receive {
        input.extend(part?);
    }
    String::from_utf8(input).context("standard input is not text")
}

async fn repl(mut agent: Agent, config: &Config, mut prompt: Option<String>) -> Result<()> {
    let mut editor = input::editor()?;
    let past = config::home()?.join("prompts.txt");
    let _ = editor.load_history(&past);
    agent.editor = Some(input::editor()?);

    ui::banner(
        &agent.settings.model,
        &agent.provider.name,
        &agent.workspace.root.display().to_string(),
        agent.mode.name(),
    );

    let mut exiting = false;
    loop {
        let input = match prompt.take() {
            Some(prompt) => prompt,
            None => match read_message(&mut editor, agent.mode) {
                Ok(input) => input,
                Err(ReadlineError::Interrupted) if !exiting => {
                    exiting = true;
                    ui::note("Press Ctrl+C again to leave.");
                    continue;
                }
                Err(ReadlineError::Interrupted | ReadlineError::Eof) => return Ok(()),
                Err(e) => return Err(e.into()),
            },
        };
        exiting = false;
        let input = input.trim();
        if input.is_empty() {
            continue;
        }
        let _ = editor.add_history_entry(input);
        if editor.save_history(&past).is_err() {
            // The directory may not exist yet; nothing is lost but the prompt history.
            let _ = config::write_private(&past, "").and_then(|()| Ok(editor.save_history(&past)?));
        }

        let result = match input.strip_prefix('/') {
            Some("exit" | "quit") => return Ok(()),
            Some(command) => slash(&mut agent, config, command).await,
            None => {
                let (started, before) = (std::time::Instant::now(), agent.total);
                agent.run(input).await.map(|outcome| {
                    let stopped = if outcome == Outcome::Interrupted { "Stopped · " } else { "" };
                    let input = ui::short_number(agent.total.input - before.input);
                    let output = ui::short_number(agent.total.output - before.output);
                    eprintln!();
                    ui::note(&format!("{stopped}{}s · {input} tokens in · {output} out", started.elapsed().as_secs()));
                })
            }
        };
        if let Err(e) = result {
            ui::error(&format!("{e:#}"));
        }
        eprintln!();
    }
}

/// Reads a message. A line that ends with a backslash continues on the next one.
fn read_message(editor: &mut Editor, mode: Mode) -> rustyline::Result<String> {
    let mut message = String::new();
    let mut prompt = if mode == Mode::Ask { "› ".to_string() } else { format!("{} › ", mode.name()) };
    loop {
        let line = editor.readline(&input::prompt(&prompt))?;
        match line.strip_suffix('\\') {
            Some(line) => message += &format!("{line}\n"),
            None => return Ok(message + &line),
        }
        prompt = "… ".into();
    }
}

async fn slash(agent: &mut Agent, config: &Config, command: &str) -> Result<()> {
    let mut words = command.split_whitespace();
    let name = words.next().unwrap_or_default();
    let (first, second) = (words.next(), words.next());
    match (name, first) {
        ("help", _) => {
            eprintln!();
            for (command, text) in input::HELP {
                eprintln!("  {CYAN}{command:<23}{RESET} {text}");
            }
        }
        ("model", None) => eprintln!("{}", agent.settings.model),
        ("model", Some(model)) => {
            agent.settings.model = model.into();
            ui::note(&format!("Now using {model}. Make it the default with `drone use {} {model}`", agent.provider.name));
        }
        ("models", _) => {
            for model in agent.models().await? {
                eprintln!("{}", ui::clean(&model));
            }
        }
        ("provider", None) => eprintln!("{}", agent.provider.name),
        ("provider", Some(name)) => {
            let provider = config.provider(name)?;
            check_key(&provider)?;
            let model = config.model_for(&provider, second)?;
            agent.switch(provider, model)?;
            ui::note(&format!("Now using {} from {name}", agent.settings.model));
        }
        ("mode", None) => eprintln!("{}", agent.mode.name()),
        ("mode", Some(mode)) => {
            agent.mode = <Mode as clap::ValueEnum>::from_str(mode, true)
                .map_err(|_| anyhow::anyhow!("unknown mode '{mode}'; use plan, ask, edit or full"))?;
            ui::note(&format!("mode: {}", agent.mode.name()));
        }
        ("compact", _) => {
            if agent.compact(false).await? {
                ui::note("Summarized.");
            }
        }
        ("clear", _) => {
            agent.clear()?;
            ui::note("Started a new conversation.");
        }
        ("usage", _) => {
            let t = agent.total;
            eprintln!("{} tokens in ({} from cache), {} out", t.input, t.cached, t.output);
        }
        (name, _) => bail!("unknown command /{name}; see /help"),
    }
    Ok(())
}
