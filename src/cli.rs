//! Parse launch intent before resolving directories, credentials or sessions.

use anyhow::{bail, ensure, Context, Result};
use client_core::ModelChoice;
use identity::SessionId;
use profiles::TransportSecurity;

#[derive(Debug)]
pub(crate) enum Command {
    Help,
    Version,
    /// Pair or reconnect an OpenCode server, then exit.
    Pair {
        input: String,
        security: TransportSecurity,
    },
    /// Forget a saved profile, then exit.
    Unpair {
        name: String,
    },
    Run(Launch),
}

/// A saved-profile protocol family. It is never inferred from a model or a
/// provider name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Harness {
    OpenCode,
    Codex,
    Amaretto,
}

impl Harness {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "opencode" => Ok(Self::OpenCode),
            "codex" => Ok(Self::Codex),
            "amaretto" => Ok(Self::Amaretto),
            _ => bail!("--harness must be opencode, codex or amaretto, got {value:?}"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Launch {
    pub(crate) target: Target,
    pub(crate) mode: Mode,
    pub(crate) model: Option<ModelChoice>,
    pub(crate) directory: Option<String>,
    pub(crate) server: Option<String>,
    pub(crate) additional: Vec<String>,
    pub(crate) security: TransportSecurity,
    /// Saved profiles to register, primary first. Empty means "not selected
    /// from storage".
    pub(crate) profiles: Vec<String>,
    /// Optional family filter for `--profile`, or the family to resolve when
    /// no `--profile` was named.
    pub(crate) harness: Option<Harness>,
}

impl Launch {
    /// Whether the launch reads saved profiles instead of an explicit endpoint
    /// or the registered local OpenCode service.
    #[must_use]
    pub(crate) fn uses_saved_profiles(&self) -> bool {
        !self.profiles.is_empty() || self.harness.is_some()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Target {
    New {
        prompt: Option<String>,
    },
    Resume {
        id: SessionId,
        prompt: Option<String>,
    },
    Continue {
        prompt: Option<String>,
    },
    Overview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Interactive,
    Text,
    Json,
}

pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> Result<Command> {
    let mut args = args.into_iter();
    let mut server = None;
    let mut directory = None;
    let mut resume = None;
    let mut model = None;
    let mut additional = Vec::new();
    let mut positional = Vec::new();
    let mut literal_positionals = false;
    let mut security = None;
    let mut print = None;
    let mut json = None;
    let mut continue_last = None;
    let mut overview = None;
    let mut profiles: Vec<String> = Vec::new();
    let mut harness = None;
    let mut pair = None;
    let mut unpair = None;
    // Help and version are recorded, not returned, so the rest of the
    // command line is still parsed and validated before they are honored.
    // The first one named wins, matching the old short-circuit order.
    let mut shortcut: Option<Command> = None;

    while let Some(arg) = args.next() {
        if arg == "--" {
            literal_positionals = true;
            positional.extend(args);
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .map(str::to_owned)
                .or_else(|| args.next().filter(|value| !value.starts_with('-')))
                .filter(|value| !value.trim().is_empty())
                .with_context(|| format!("supply a value after {flag}"))
        };

        match flag {
            "--help" | "-h" if inline.is_none() => {
                if shortcut.is_none() {
                    shortcut = Some(Command::Help);
                }
            }
            "--version" | "-v" if inline.is_none() => {
                if shortcut.is_none() {
                    shortcut = Some(Command::Version);
                }
            }
            "--server" => set_once(&mut server, value()?, flag)?,
            "--cwd" => set_once(&mut directory, value()?, flag)?,
            "--resume" | "-r" => set_once(&mut resume, SessionId::try_new(value()?)?, flag)?,
            "--model" | "-m" => set_once(&mut model, model_choice(&value()?)?, flag)?,
            "--also" => additional.push(value()?),
            "--allow-plaintext" if inline.is_none() => {
                set_once(&mut security, TransportSecurity::AllowPlaintext, flag)?;
            }
            "--print" | "-p" if inline.is_none() => set_once(&mut print, (), flag)?,
            "--json" if inline.is_none() => set_once(&mut json, (), flag)?,
            "--continue" | "-c" if inline.is_none() => set_once(&mut continue_last, (), flag)?,
            "--overview" if inline.is_none() => set_once(&mut overview, (), flag)?,
            "--profile" => profiles.push(value()?),
            "--harness" => {
                let parsed = Harness::parse(&value()?)?;
                set_once(&mut harness, parsed, flag)?;
            }
            "--pair" => set_once(&mut pair, value()?, flag)?,
            "--unpair" => set_once(&mut unpair, value()?, flag)?,
            _ if flag.starts_with('-') && arg != "-" => bail!("unknown option {flag}"),
            _ => positional.push(arg),
        }
    }

    let is_url = |value: &String| value.starts_with("http://") || value.starts_with("https://");
    let saved = !profiles.is_empty() || harness.is_some();

    // Standalone lifecycle commands: they touch no terminal, target or prompt.
    let mut standalone: Option<Command> = None;
    if let Some(input) = pair {
        ensure!(
            unpair.is_none() && !saved && server.is_none() && additional.is_empty(),
            "--pair cannot be combined with a profile, endpoint or --unpair"
        );
        ensure!(
            overview.is_none()
                && resume.is_none()
                && continue_last.is_none()
                && print.is_none()
                && json.is_none()
                && model.is_none()
                && positional.is_empty()
                && directory.is_none(),
            "--pair does not take a target, model or prompt"
        );
        standalone = Some(Command::Pair {
            input,
            security: security.unwrap_or(TransportSecurity::TlsOnly),
        });
    } else if let Some(name) = unpair {
        ensure!(
            !saved && server.is_none() && additional.is_empty(),
            "--unpair cannot be combined with a profile or endpoint"
        );
        ensure!(
            overview.is_none()
                && resume.is_none()
                && continue_last.is_none()
                && print.is_none()
                && json.is_none()
                && model.is_none()
                && positional.is_empty()
                && directory.is_none(),
            "--unpair does not take a target, model or prompt"
        );
        standalone = Some(Command::Unpair { name });
    }

    ensure!(
        !saved || (server.is_none() && additional.is_empty()),
        "--profile and --harness supply the endpoint; do not also pass --server or --also"
    );
    let mut seen_profiles = std::collections::BTreeSet::new();
    for name in &profiles {
        ensure!(
            seen_profiles.insert(name.to_ascii_lowercase()),
            "profile {name:?} was supplied more than once"
        );
    }
    ensure!(
        profiles.len() <= 1 || resume.is_none(),
        "--resume needs exactly one --profile"
    );

    let legacy_print = !literal_positionals
        && print.is_some()
        && server.is_none()
        && directory.is_none()
        && !saved
        && matches!(positional.as_slice(), [prompt, url, _, ..] if !is_url(prompt) && is_url(url));
    let mut positional = positional.into_iter().peekable();
    let legacy_prompt = if legacy_print {
        positional.next()
    } else {
        None
    };
    if (legacy_print
        || (!literal_positionals
            && print.is_none()
            && !saved
            && positional.peek().is_some_and(is_url)))
        && server.is_none()
        && directory.is_none()
        && positional.len() > 1
    {
        server = positional.next();
        directory = positional.next();
        if let Some(id) = positional.next() {
            set_once(&mut resume, SessionId::try_new(id)?, "--resume")?;
        }
        ensure!(
            positional.peek().is_none(),
            "too many legacy target arguments"
        );
    }
    ensure!(
        server.is_none() || directory.is_some(),
        "pass --cwd with the directory as named by the explicit OpenCode server"
    );
    let prompt = legacy_prompt.or_else(|| positional.next());
    ensure!(
        positional.next().is_none(),
        "quote the prompt as one argument"
    );
    ensure!(
        prompt.as_ref().is_none_or(|text| !text.trim().is_empty()),
        "the prompt is empty"
    );
    ensure!(json.is_none() || print.is_some(), "--json requires --print");
    ensure!(
        print.is_none() || prompt.is_some(),
        "--print requires a prompt"
    );
    ensure!(
        resume.is_none() || continue_last.is_none(),
        "--resume conflicts with --continue"
    );

    let target = if overview.is_some() {
        ensure!(
            prompt.is_none() && resume.is_none() && continue_last.is_none() && model.is_none(),
            "--overview conflicts with a prompt, --resume, --continue or --model"
        );
        Target::Overview
    } else if let Some(id) = resume {
        Target::Resume { id, prompt }
    } else if continue_last.is_some() {
        Target::Continue { prompt }
    } else {
        Target::New { prompt }
    };
    let mode = match (print, json) {
        (_, Some(())) => Mode::Json,
        (Some(()), None) => Mode::Text,
        (None, None) => Mode::Interactive,
    };
    // Only now, after every validation above, are shortcuts and standalone
    // lifecycle commands honored.
    if let Some(shortcut) = shortcut {
        return Ok(shortcut);
    }
    if let Some(standalone) = standalone {
        return Ok(standalone);
    }
    Ok(Command::Run(Launch {
        target,
        mode,
        model,
        directory,
        server,
        additional,
        security: security.unwrap_or(TransportSecurity::TlsOnly),
        profiles,
        harness,
    }))
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<()> {
    ensure!(slot.is_none(), "duplicate option {flag}");
    *slot = Some(value);
    Ok(())
}

fn model_choice(text: &str) -> Result<ModelChoice> {
    let (reference, variant) = match text.split_once('#') {
        Some((reference, variant)) => (reference, Some(variant)),
        None => (text, None),
    };
    let (provider, model) = reference
        .split_once('/')
        .context("model must be provider/model[#variant]")?;
    let valid = |part: &str| {
        !part.is_empty()
            && !part.contains(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '#')
    };
    ensure!(
        valid(provider) && valid(model) && variant.is_none_or(valid),
        "model must be provider/model[#variant]"
    );
    Ok(ModelChoice {
        provider: provider.to_owned(),
        model: model.to_owned(),
        variant: variant.map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::{parse, Command, Launch, Mode, Target};

    fn launch(args: &[&str]) -> Launch {
        let Command::Run(launch) =
            parse(args.iter().map(|arg| (*arg).to_owned())).expect("valid launch")
        else {
            panic!("expected launch request");
        };
        launch
    }

    #[test]
    fn model_and_positional_prompt_are_interactive() {
        let launch = launch(&["-m", "opencode/deepseek-4.1#high", "my prompt here"]);
        assert_eq!(launch.mode, Mode::Interactive);
        assert_eq!(
            launch.target,
            Target::New {
                prompt: Some("my prompt here".to_owned())
            }
        );
        assert_eq!(launch.directory, None);
        let model = launch.model.expect("explicit model");
        assert_eq!(
            (
                model.provider.as_str(),
                model.model.as_str(),
                model.variant.as_deref()
            ),
            ("opencode", "deepseek-4.1", Some("high"))
        );
    }

    #[test]
    fn flags_after_prompt_and_end_of_options_preserve_text() {
        let request = launch(&[
            "first line\n日本語",
            "-p",
            "--model=openrouter/vendor/model#high",
            "--json",
        ]);
        assert_eq!(request.mode, Mode::Json);
        assert_eq!(
            request.target,
            Target::New {
                prompt: Some("first line\n日本語".to_owned())
            }
        );
        assert_eq!(request.model.expect("model").model, "vendor/model");
        assert_eq!(
            launch(&["--", "-literal"]).target,
            Target::New {
                prompt: Some("-literal".to_owned())
            }
        );
    }

    #[test]
    fn rejects_conflicting_and_incomplete_arguments() {
        for args in [
            vec!["--json", "prompt"],
            vec!["--print"],
            vec!["-m", "provider/model#"],
            vec!["-m", "provider/model#high#low"],
            vec!["-m", "--json"],
            vec!["-m", "a/b", "--model=c/d"],
            vec!["-c", "-r", "ses_a"],
            vec!["--server", "https://host"],
            vec!["one", "two"],
            vec!["--harness", "claude"],
            vec!["--profile", "a", "--profile", "A"],
            vec!["--profile", "a", "--server", "https://host"],
            vec!["--harness", "codex", "--also", "https://host"],
            vec!["--profile", "a", "--profile", "b", "-r", "ses_a"],
            vec!["--pair", "https://host/auth/connect/x", "prompt"],
            vec!["--unpair", "a", "-m", "a/b"],
            vec!["--overview", "-m", "a/b"],
            vec!["--overview", "--model=a/b"],
        ] {
            assert!(
                parse(args.iter().map(|arg| (*arg).to_owned())).is_err(),
                "accepted {args:?}"
            );
        }
    }

    #[test]
    fn help_and_version_are_honored_only_after_validation() {
        assert!(matches!(
            parse(["--help"].iter().map(|arg| (*arg).to_owned())),
            Ok(Command::Help)
        ));
        assert!(matches!(
            parse(["prompt", "--version"].iter().map(|arg| (*arg).to_owned())),
            Ok(Command::Version)
        ));
        // The first shortcut named wins.
        assert!(matches!(
            parse(["--version", "--help"].iter().map(|arg| (*arg).to_owned())),
            Ok(Command::Version)
        ));
        for args in [
            vec!["--print", "--help"],
            vec!["--help", "--bogus"],
            vec!["--bogus", "--help"],
            vec!["--help", "--json", "prompt"],
        ] {
            assert!(
                parse(args.iter().map(|arg| (*arg).to_owned())).is_err(),
                "accepted {args:?}"
            );
        }
    }
    #[test]
    fn saved_profiles_and_harness_are_explicit() {
        let request = launch(&["--profile", "Work", "--harness", "codex", "my prompt"]);
        assert_eq!(request.profiles, vec!["Work".to_owned()]);
        assert_eq!(request.harness, Some(super::Harness::Codex));
        assert!(request.uses_saved_profiles());
        assert_eq!(
            request.target,
            Target::New {
                prompt: Some("my prompt".to_owned())
            }
        );
        assert_eq!(request.server, None);
        assert_eq!(request.directory, None);

        let two = launch(&["--profile=First", "--profile=Second"]);
        assert_eq!(two.profiles, vec!["First".to_owned(), "Second".to_owned()]);
        assert_eq!(two.harness, None);
        assert!(two.uses_saved_profiles());

        let by_harness = launch(&["--harness=opencode", "--cwd", "C:\\work dir\\repo"]);
        assert_eq!(by_harness.harness, Some(super::Harness::OpenCode));
        assert_eq!(by_harness.directory.as_deref(), Some("C:\\work dir\\repo"));
        assert!(
            by_harness.uses_saved_profiles(),
            "harness selects saved profiles"
        );

        let amaretto = launch(&["--harness", "amaretto", "--profile", "Daily"]);
        assert_eq!(amaretto.harness, Some(super::Harness::Amaretto));
        assert_eq!(amaretto.profiles, vec!["Daily".to_owned()]);
        assert!(amaretto.uses_saved_profiles());
    }

    #[test]
    fn pairing_and_unpairing_are_standalone_commands() {
        let Ok(Command::Pair { input, security: _ }) = parse(
            ["--pair", "https://host/auth/connect/abc"]
                .iter()
                .map(|arg| (*arg).to_owned()),
        ) else {
            panic!("expected a pairing request");
        };
        assert_eq!(input, "https://host/auth/connect/abc");

        let Ok(Command::Unpair { name }) =
            parse(["--unpair", "Work"].iter().map(|arg| (*arg).to_owned()))
        else {
            panic!("expected an unpair request");
        };
        assert_eq!(name, "Work");
    }

    #[test]
    fn a_quoted_prompt_stays_one_argument_after_saved_profile_flags() {
        let request = launch(&["--profile", "Work", "--", "-m not a flag"]);
        assert_eq!(
            request.target,
            Target::New {
                prompt: Some("-m not a flag".to_owned())
            }
        );
        assert!(
            parse(
                ["--profile", "Work", "one", "two"]
                    .iter()
                    .map(|arg| (*arg).to_owned())
            )
            .is_err(),
            "two positional words are a quoting error"
        );
    }
}
