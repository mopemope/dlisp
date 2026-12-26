//! Lossless lexical boundaries for the parser preflight and source tools.
//! This iterator also covers incomplete input. Only the parser decides validity.
use super::is_symbol_char;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Whitespace,
    Comment,
    Open,
    Close,
    Prefix,
    String,
    Integer,
    Float,
    Atom,
    Unknown,
}

/// Exact source spelling and a half-open UTF-8 byte range.
#[derive(Debug, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub range: Range<usize>,
}

pub fn tokens(source: &str) -> impl Iterator<Item = Token<'_>> {
    let mut offset = 0;
    std::iter::from_fn(move || {
        let start = offset;
        let input = &source[start..];
        let first = input.chars().next()?;
        let (kind, len) = match first {
            c if c.is_whitespace() => (Kind::Whitespace, run(input, char::is_whitespace)),
            ';' => {
                let end = match input.find('\n') {
                    Some(n) if input[..n].ends_with('\r') => n - 1,
                    Some(n) => n,
                    None => input.len(),
                };
                (Kind::Comment, end)
            }
            // As in the reader, backslashes do not escape a double quote.
            '"' => (
                Kind::String,
                input[1..].find('"').map_or(input.len(), |n| n + 2),
            ),
            '#' if input.starts_with("#{") => (Kind::Open, 2),
            '(' | '[' | '{' => (Kind::Open, 1),
            ')' | ']' | '}' => (Kind::Close, 1),
            ',' if input.starts_with(",@") => (Kind::Prefix, 2),
            '\'' | '`' | ',' => (Kind::Prefix, 1),
            c if is_symbol_char(c) => atom(input),
            _ => (Kind::Unknown, first.len_utf8()),
        };
        offset += len;
        Some(Token {
            kind,
            text: &input[..len],
            range: start..offset,
        })
    })
}

fn run(input: &str, matches: impl Fn(char) -> bool) -> usize {
    input.find(|c| !matches(c)).unwrap_or(input.len())
}

fn atom(input: &str) -> (Kind, usize) {
    let end = run(input, is_symbol_char);
    let word = &input[..end];
    let digits = word.strip_prefix('-').unwrap_or(word);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return (Kind::Atom, end);
    }
    if let Some(rest) = input[end..].strip_prefix('.') {
        let fraction = run(rest, |c| c.is_ascii_digit());
        if fraction > 0 {
            return (Kind::Float, end + 1 + fraction);
        }
    }
    (Kind::Integer, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstructs_every_byte_even_on_incomplete_input() {
        for source in [
            "",
            " ; 猫\r\n`(' x , @y ,@z {:k 01 :k -1.20})\t",
            "\"a ; [\r\n日本語\";EOF",
            "🙂 ] '. \"unfinished\n",
            " ;last\r",
        ] {
            let mut rebuilt = String::new();
            for token in tokens(source) {
                assert_eq!(token.range.start, rebuilt.len());
                assert!(!token.text.is_empty());
                assert_eq!(&source[token.range], token.text);
                rebuilt.push_str(token.text);
            }
            assert_eq!(rebuilt, source);
        }
    }

    #[test]
    fn distinguishes_reader_boundaries_and_keeps_comments_out_of_strings() {
        use Kind::*;
        let source = ",'`,@猫[-01 1.20foo 1x :a]\";()\";end\r\n";
        assert_eq!(
            tokens(source).map(|t| (t.kind, t.text)).collect::<Vec<_>>(),
            [
                (Prefix, ","),
                (Prefix, "'"),
                (Prefix, "`"),
                (Prefix, ",@"),
                (Atom, "猫"),
                (Open, "["),
                (Integer, "-01"),
                (Whitespace, " "),
                (Float, "1.20"),
                (Atom, "foo"),
                (Whitespace, " "),
                (Atom, "1x"),
                (Whitespace, " "),
                (Atom, ":a"),
                (Close, "]"),
                (String, "\";()\""),
                (Comment, ";end"),
                (Whitespace, "\r\n"),
            ]
        );
    }
}
