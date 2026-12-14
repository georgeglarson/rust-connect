//! The command line's help in the user's language
//!
//! Single Responsibility: translate what clap has of a command.

use clap::builder::StyledStr;
use clap::{Arg, ArgAction, Command};

const USAGE: &str = text!("Usage:");
const COMMANDS: &str = text!("Commands");
const ARGUMENTS: &str = text!("Arguments");
const OPTIONS: &str = text!("Options");
const HELP: &str = text!("Print help");
const VERSION: &str = text!("Print version");

/// `command` and the ones below it, with their help translated.
pub fn translated(command: Command) -> Command {
    let is_translated = super::text(USAGE) != USAGE;
    let command = with(command, &|text| super::text(text).to_string());
    if is_translated {
        headed(command, &super::text)
    } else {
        command
    }
}

fn with(mut command: Command, translate: &dyn Fn(&str) -> String) -> Command {
    let ours = |text: Option<&StyledStr>| {
        let text = text?.to_string();
        let found = translate(&text);
        (found != text).then_some(found)
    };
    if let Some(text) = ours(command.get_about()) {
        command = command.about(text);
    }
    if let Some(text) = ours(command.get_long_about()) {
        command = command.long_about(text);
    }
    if let Some(text) = ours(command.get_after_help()) {
        command = command.after_help(text);
    }
    command
        .mut_args(|mut arg| {
            if let Some(text) = ours(arg.get_help()) {
                arg = arg.help(text);
            }
            if let Some(text) = ours(arg.get_long_help()) {
                arg = arg.long_help(text);
            }
            arg
        })
        .mut_subcommands(|command| with(command, translate))
}

/// clap's own words in it. It takes others for its headings, but its two
/// options have to be made anew for them to be below the same one.
fn headed(command: Command, translate: &dyn Fn(&'static str) -> &'static str) -> Command {
    let usage = translate(USAGE);
    let has_version = command.get_version().is_some();
    let help = Arg::new("help").short('h').long("help");
    let mut command = command
        .disable_help_flag(true)
        .arg(help.action(ArgAction::Help).help(translate(HELP)));
    if has_version {
        let version = Arg::new("version").short('V').long("version");
        command = command
            .disable_version_flag(true)
            .arg(version.action(ArgAction::Version).help(translate(VERSION)));
    }
    command
        .help_template(format!(
            "{{before-help}}{{about-with-newline}}\n{usage} {{usage}}\n\n{{all-args}}{{after-help}}"
        ))
        .subcommand_help_heading(translate(COMMANDS))
        .mut_args(|arg| {
            let heading = if arg.is_positional() {
                ARGUMENTS
            } else {
                OPTIONS
            };
            arg.help_heading(translate(heading))
        })
        .mut_subcommands(|command| headed(command, translate))
}

/// The texts [`translated`] looks up, of this command only.
pub fn texts(command: &Command) -> Vec<String> {
    let own = [
        command.get_about(),
        command.get_long_about(),
        command.get_after_help(),
    ];
    let args = command.get_arguments();
    let args = args.flat_map(|arg| [arg.get_help(), arg.get_long_help()]);
    let all = own.into_iter().chain(args).flatten();
    all.map(ToString::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// All of it, also what clap writes itself.
    #[test]
    fn no_word_of_the_help_stays_as_it_was() {
        let loud = |text: &str| text.to_uppercase();
        let command = with(crate::cli::Cli::command(), &loud);
        let mut command = headed(command, &|text| loud(text).leak());
        command.build();
        let share = command.find_subcommand_mut("share").map(|share| {
            let short = share.render_help().to_string();
            short + &share.render_long_help().to_string()
        });
        let all = command.render_help().to_string() + &share.unwrap_or_default();
        for heading in [
            "USAGE: rust-connect",
            "\nCOMMANDS:",
            "\nOPTIONS:",
            "\nARGUMENTS:",
        ] {
            assert!(all.contains(heading), "{heading}: {all}");
        }
        for english in [
            "Usage:",
            "\nOptions:",
            "\nArguments:",
            "Print help\n",
            "Print version",
        ] {
            assert!(!all.contains(english), "{english}: {all}");
        }
        command.debug_assert();
    }
}
