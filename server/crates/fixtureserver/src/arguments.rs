//! What the command is asked for.

use base::{Result, bail, err};

const USAGE: &str = "usage: fixtureserver [-port <port>] [-flow <name> | -flow all]";

/// What the command is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arguments {
    /// The port of loopback to serve on.
    pub port: u16,
    /// What to deliver instead of serving.
    pub flow: Option<Flow>,
}

/// The delivery flows to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Flow {
    Every,
    Named(String),
}

impl Arguments {
    /// Reads the options, each with one dash or two and its value after a space or `=`; the usage as the error for others.
    pub fn read(arguments: &[String]) -> Result<Arguments> {
        let mut read = Arguments { port: 4312, flow: None };
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let option = argument.strip_prefix("--").or(argument.strip_prefix('-')).unwrap_or_default();
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, value),
                None => (option, arguments.next().ok_or_else(|| err!("{USAGE}"))?.as_str()),
            };
            match name {
                "port" => read.port = value.parse().map_err(|_| err!("{USAGE}"))?,
                "flow" => {
                    read.flow = match value {
                        "" => None,
                        "all" => Some(Flow::Every),
                        name => Some(Flow::Named(name.to_owned())),
                    }
                }
                _ => bail!("{USAGE}"),
            }
        }
        Ok(read)
    }
}
