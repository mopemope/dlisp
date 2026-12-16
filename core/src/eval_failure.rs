//! Failure channel for evaluation.
//!
//! `Message` and `Located` carry the same catchable string. The latter also
//! records a source location for an uncaught diagnostic.
//! `Recur` carries arguments back to the nearest enclosing `loop`; it must
//! not be intercepted by error handling while propagating.

use crate::ast::Value;
use crate::parser::SourceSpan;
use crate::parser::diagnostics::{escape_controls, escape_source_name, format_at};
use std::fmt;

#[derive(Debug, Clone)]
pub enum EvalFailure {
    Message(String),
    Located { message: String, span: SourceSpan },
    Recur(Vec<Value>),
}

impl EvalFailure {
    /// Keep the innermost known site. Recur remains pure control flow.
    pub(crate) fn at(self, span: SourceSpan) -> Self {
        match self {
            Self::Message(message) => Self::Located { message, span },
            other => other,
        }
    }

    /// Only the reporting boundary adds source context, never Display or catch.
    pub fn diagnostic(&self, label: &str, thrown: Option<&Value>) -> String {
        let text = match (self, thrown) {
            (Self::Message(message) | Self::Located { message, .. }, Some(value))
                if message == "DLISP_THROW" =>
            {
                format!("{label}: {}", escape_controls(&value.to_string(), false))
            }
            _ => format!("{label}: {self}"),
        };
        match self {
            Self::Located { span, .. } => format_at(
                &escape_source_name(span.source_id.name()),
                span.source_id.text(),
                span.range.start,
                &text,
            ),
            _ => text,
        }
    }

    pub fn message(msg: impl Into<String>) -> Self {
        EvalFailure::Message(msg.into())
    }
}

impl From<String> for EvalFailure {
    fn from(msg: String) -> Self {
        EvalFailure::Message(msg)
    }
}

impl fmt::Display for EvalFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvalFailure::Message(msg) | EvalFailure::Located { message: msg, .. } => {
                write!(f, "{msg}")
            }
            // Reached the top level without an enclosing loop.
            EvalFailure::Recur(_) => write!(f, "recur outside loop"),
        }
    }
}

impl std::error::Error for EvalFailure {}
