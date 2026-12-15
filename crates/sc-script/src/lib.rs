#![forbid(unsafe_code)]
//! ArgScript lexer, parser, preprocessor and ER2 rule-link evaluator.

pub mod ast;
pub mod er2;
pub mod lexer;
pub mod parser;

use std::fmt;

/// Crate name.
pub const CRATE_NAME: &str = "sc-script";

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// Lexical error.
    Lex {
        /// 1-based line.
        line: usize,
        /// Description.
        message: String,
    },
    /// Syntax / structure error.
    Parse {
        /// 1-based line (0 when unknown).
        line: usize,
        /// Description.
        message: String,
    },
    /// Command not present in the registry.
    UnknownCommand {
        /// 1-based line.
        line: usize,
        /// Command name.
        name: String,
    },
    /// `$var` referenced but never defined.
    UndefinedVariable(String),
    /// Include resolution failure.
    Include(String),
    /// ER2 parse or evaluation failure.
    Er2(String),
}

impl Error {
    /// Builds a lexical error.
    pub fn lex(line: usize, message: impl Into<String>) -> Self {
        Error::Lex {
            line,
            message: message.into(),
        }
    }
    /// Builds a parse error.
    pub fn parse(line: usize, message: impl Into<String>) -> Self {
        Error::Parse {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Lex { line, message } => write!(f, "lex error at line {line}: {message}"),
            Error::Parse { line, message } => write!(f, "parse error at line {line}: {message}"),
            Error::UnknownCommand { line, name } => {
                write!(f, "unknown command '{name}' at line {line}")
            }
            Error::UndefinedVariable(n) => write!(f, "undefined variable '{n}'"),
            Error::Include(m) => write!(f, "include error: {m}"),
            Error::Er2(m) => write!(f, "er2 error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<sc_io::Error> for Error {
    fn from(e: sc_io::Error) -> Self {
        Error::Include(e.to_string())
    }
}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name() {
        assert_eq!(CRATE_NAME, "sc-script");
    }

    #[test]
    fn error_display() {
        assert!(Error::lex(3, "x").to_string().contains("line 3"));
        assert!(Error::UndefinedVariable("a".into()).to_string().contains('a'));
    }

    #[test]
    fn from_io_error() {
        let e: Error = sc_io::Error::UnexpectedEof.into();
        assert!(matches!(e, Error::Include(_)));
    }
}
