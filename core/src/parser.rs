use crate::ast::Value;
use chumsky::prelude::*;

pub mod diagnostics;

/// Maximum allowed expression nesting depth accepted by [`parse`].
///
/// Inputs deeper than this are rejected with a tidy parse error before the
/// recursive descent parser (or the evaluator) can overflow the stack.
/// Measured crash points put the parser above this limit by a wide margin.
pub const MAX_EXPRESSION_NESTING: usize = 4096;

/// The parser's symbol-character set, mirrored from the `symbol_char`
/// combinator below so scanning skips the same token shapes.
fn is_symbol_char(c: char) -> bool {
    c.is_alphanumeric() || "+-*/!@$%^&_=<>?:".contains(c)
}

enum ScanError {
    /// Byte offset of the opener that would exceed the nesting limit.
    TooDeep(usize),
    /// Byte offset of the start of an out-of-range integer literal.
    IntOverflow(usize),
}

/// Single left-to-right pass over the source, ahead of the real parser.
///
/// Tracks bracket and reader-prefix nesting (skipping strings and comments) and
/// detects integer literals whose digit runs do not fit in `i64`. Symbol
/// runs (e.g. `my-123456…`) are skipped as a whole so only true numeric
/// literals are range-checked.
fn scan_source(src: &str) -> Result<(), ScanError> {
    let mut depth: usize = 0;
    let mut pending_prefixes: usize = 0;
    // Prefixes wrapping each open collection finish when that collection closes.
    let mut collection_prefixes = Vec::new();
    let mut in_string = false;
    let mut in_comment = false;
    let mut chars = src.char_indices().peekable();

    while let Some((start, c)) = chars.next() {
        if in_comment {
            if c == '\n' {
                in_comment = false;
            }
            continue;
        }
        if in_string {
            if c == '"' {
                in_string = false;
                depth -= pending_prefixes;
                pending_prefixes = 0;
            }
            continue;
        }
        match c {
            ';' => in_comment = true,
            '"' => in_string = true,
            '(' | '[' | '{' => {
                if depth == MAX_EXPRESSION_NESTING {
                    return Err(ScanError::TooDeep(start));
                }
                depth += 1;
                collection_prefixes.push(pending_prefixes);
                pending_prefixes = 0;
            }
            ')' | ']' | '}' => {
                depth = depth
                    .saturating_sub(1 + pending_prefixes + collection_prefixes.pop().unwrap_or(0));
                pending_prefixes = 0;
            }
            '\'' | '`' | ',' => {
                if depth == MAX_EXPRESSION_NESTING {
                    return Err(ScanError::TooDeep(start));
                }
                depth += 1;
                pending_prefixes += 1;
                if c == ',' && chars.peek().is_some_and(|&(_, next)| next == '@') {
                    chars.next();
                }
            }
            c if is_symbol_char(c) => {
                // Consume the whole symbol-style run, then range-check it
                // only when it is exactly an optionally-signed digit run.
                let mut end = start + c.len_utf8();
                while let Some(&(i, next)) = chars.peek() {
                    if !is_symbol_char(next) {
                        break;
                    }
                    end = i + next.len_utf8();
                    chars.next();
                }
                let token = &src[start..end];
                let digits = token.strip_prefix('-').unwrap_or(token);
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    // A decimal's integer and fractional parts are not i64 literals.
                    let mut after_token = chars.clone();
                    let is_float = after_token.next().is_some_and(|(_, c)| c == '.')
                        && after_token.next().is_some_and(|(_, c)| c.is_ascii_digit());
                    if is_float {
                        chars.next(); // decimal point
                        while chars.peek().is_some_and(|&(_, c)| c.is_ascii_digit()) {
                            chars.next();
                        }
                    } else if token.parse::<i64>().is_err() {
                        // Parse with the sign kept so i64::MIN stays valid.
                        return Err(ScanError::IntOverflow(start));
                    }
                }
                depth -= pending_prefixes;
                pending_prefixes = 0;
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn parser<'src>() -> impl Parser<'src, &'src str, Vec<Value>, extra::Err<Rich<'src, char>>> {
    // Scan an entire decimal run, including leading zeroes. An integer
    // prefix followed by more symbol characters belongs to the identifier.
    let not_symbol_next = any()
        .filter(|c: &char| !is_symbol_char(*c))
        .rewind()
        .ignored()
        .or(end().to(()));

    let signed_digits = just('-').or_not().then(text::digits(10));
    let float = signed_digits
        .then(just('.'))
        .then(text::digits(10))
        .to_slice()
        .map(|s: &str| Value::Float(s.parse().unwrap()));

    let int = signed_digits
        .to_slice()
        .then_ignore(not_symbol_next)
        .try_map(|s: &str, span| {
            s.parse::<i64>()
                .map(Value::Integer)
                .map_err(|_| Rich::custom(span, "integer literal out of range"))
        });

    let boolean = just("true")
        .then_ignore(not_symbol_next)
        .to(Value::Bool(true))
        .or(just("false")
            .then_ignore(not_symbol_next)
            .to(Value::Bool(false)));

    // Lisp symbols: letters, digits, and extended characters
    let symbol_char = any().filter(|c: &char| is_symbol_char(*c));

    let symbol = symbol_char
        .repeated()
        .at_least(1)
        .collect::<String>()
        .map(Value::Symbol);

    let keyword = just(':')
        .ignore_then(symbol_char.repeated().at_least(1).collect::<String>())
        .map(Value::Keyword);

    let string = just('"')
        .ignore_then(any().filter(|c| *c != '"').repeated().collect::<String>())
        .then_ignore(just('"'))
        .map(Value::String);

    let nil = just("nil").then_ignore(not_symbol_next).to(Value::Nil);

    let comment = just(';')
        .ignore_then(any().filter(|c| *c != '\n').repeated())
        .padded();

    recursive(|expr| {
        let items = expr
            .clone()
            .padded()
            .repeated()
            .collect::<Vec<Value>>()
            .padded_by(comment.repeated())
            .padded();

        let list = items
            .clone()
            .delimited_by(just('('), just(')'))
            .map(Value::List);

        let vector = items
            .clone()
            .delimited_by(just('['), just(']'))
            .map(Value::Vector);

        let map = items
            .delimited_by(just('{'), just('}'))
            .try_map(|vec, span| {
                if vec.len() % 2 != 0 {
                    Err(Rich::custom(
                        span,
                        "Map literal must have even number of elements",
                    ))
                } else {
                    // Move parsed subtrees into the map. Cloning here would
                    // recursively walk a value before the evaluator's depth check.
                    let mut m = std::collections::HashMap::with_capacity(vec.len() / 2);
                    let mut items = vec.into_iter();
                    while let Some(key) = items.next() {
                        m.insert(key, items.next().expect("even map literal length"));
                    }
                    Ok(Value::Map(m))
                }
            });

        let reader_operand = expr.padded();
        let quoted = just('\'')
            .ignore_then(reader_operand.clone())
            .map(|v| Value::List(vec![Value::Symbol("quote".to_string()), v]));

        let backquoted = just('`')
            .ignore_then(reader_operand.clone())
            .map(|v| Value::List(vec![Value::Symbol("backquote".to_string()), v]));

        let unquoted = just(',')
            .ignore_then(just('@').or_not())
            .then(reader_operand)
            .map(|(splice, value)| {
                let name = if splice.is_some() {
                    "unquote-splicing"
                } else {
                    "unquote"
                };
                Value::List(vec![Value::Symbol(name.to_string()), value])
            });

        // Order matters: float before int, boolean/nil before symbol if strictly overlapping,
        // but here true/false/nil are specific keywords.
        choice((
            float, int, boolean, nil, string, list, vector, map, quoted, backquoted, unquoted,
            keyword, // keyword before symbol since both start with alphanumeric but keyword has :
            symbol,  // symbol is last catch-all for identifiers
        ))
        .padded_by(comment.repeated()) // parsing comments trailing/surrounding values
    })
    .padded()
    .repeated()
    .collect()
    .padded_by(comment.repeated())
    .padded()
    .then_ignore(end())
}

pub fn parse(src: &str) -> Result<Vec<Value>, Vec<Rich<'_, char>>> {
    if let Err(err) = scan_source(src) {
        let (pos, msg) = match err {
            ScanError::TooDeep(pos) => (
                pos,
                format!(
                    "expression nesting too deep (exceeds limit {})",
                    MAX_EXPRESSION_NESTING
                ),
            ),
            ScanError::IntOverflow(pos) => (pos, "integer literal out of range".to_string()),
        };
        return Err(vec![Rich::custom(SimpleSpan::from(pos..pos + 1), msg)]);
    }
    parser().parse(src).into_result()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_runs_keep_token_boundaries() {
        assert_eq!(
            parse("[012 007 01.2 012猫]").unwrap(),
            vec![Value::Vector(vec![
                Value::Integer(12),
                Value::Integer(7),
                Value::Float(1.2),
                Value::Symbol("012猫".into()),
            ])]
        );
        // A dot cannot be part of an identifier. A keyword or signed
        // number immediately following the fraction starts a new value.
        assert_eq!(
            parse("1.2:ok 0.25-3 01.2猫").unwrap(),
            vec![
                Value::Float(1.2),
                Value::Keyword("ok".into()),
                Value::Float(0.25),
                Value::Integer(-3),
                Value::Float(1.2),
                Value::Symbol("猫".into())
            ]
        );
        assert!(parse("0009223372036854775808").is_err());
        assert!(parse("-0009223372036854775809").is_err());
    }

    #[test]
    fn test_float_parts_are_not_limited_to_i64() {
        for source in [
            "9223372036854775808.5",
            "-9223372036854775809.5",
            "0.12345678901234567890123456789",
        ] {
            assert_eq!(
                parse(source).unwrap(),
                vec![Value::Float(source.parse().unwrap())]
            );
        }
    }

    #[test]
    fn test_float_fraction_preserves_leading_zeroes() {
        for source in ["0.001", "-12.00304", "1.00"] {
            assert_eq!(
                parse(source).unwrap(),
                vec![Value::Float(source.parse().unwrap())]
            );
        }
    }

    #[test]
    fn test_literal_prefixes_do_not_split_unicode_symbols() {
        for source in ["nilあ", "trueλ", "false猫"] {
            assert_eq!(parse(source).unwrap(), vec![Value::Symbol(source.into())]);
        }
    }

    #[test]
    fn test_prescan_counts_reader_prefix_nesting() {
        for prefix in ["'", "`", ",", ",@"] {
            let source = format!("{}x", prefix.repeat(MAX_EXPRESSION_NESTING + 1));
            // Check the guard directly so a regression cannot overflow the test runner.
            assert!(
                matches!(scan_source(&source), Err(ScanError::TooDeep(_))),
                "{prefix}"
            );
        }
    }

    #[test]
    fn test_prescan_counts_mixed_reader_and_bracket_nesting() {
        let source = format!(
            "{}x{}",
            "'(".repeat(MAX_EXPRESSION_NESTING / 2 + 1),
            ")".repeat(MAX_EXPRESSION_NESTING / 2 + 1)
        );
        assert!(matches!(scan_source(&source), Err(ScanError::TooDeep(_))));
    }

    #[test]
    fn test_reader_prefix_depth_resets_after_each_expression() {
        for expression in [
            "'x ",
            "'\"x\" ",
            "'(x) ",
            "'[x] ",
            "'{:x 1} ",
            "'; ignored\nx ",
        ] {
            let source = expression.repeat(MAX_EXPRESSION_NESTING + 1);
            assert!(scan_source(&source).is_ok(), "{expression}");
        }
        let source = format!("{}x", "'".repeat(MAX_EXPRESSION_NESTING));
        assert!(scan_source(&source).is_ok());
        assert!(
            scan_source(&format!(
                "\"{}\" ;{}",
                "'".repeat(10_000),
                "`".repeat(10_000)
            ))
            .is_ok()
        );
    }

    #[test]
    fn test_float_scan_does_not_hide_following_integer_overflow() {
        for source in ["1.2 9223372036854775808", "0.0001 -9223372036854775809"] {
            assert!(parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn test_parse_basics() {
        assert_eq!(parse("123").unwrap()[0], Value::Integer(123));
        assert_eq!(parse("12.3").unwrap()[0], Value::Float(12.3));
        assert_eq!(parse("true").unwrap()[0], Value::Bool(true));
        assert_eq!(parse("nil").unwrap()[0], Value::Nil);
        assert_eq!(parse("foo").unwrap()[0], Value::Symbol("foo".to_string()));
        assert_eq!(
            parse("\"bar\"").unwrap()[0],
            Value::String("bar".to_string())
        );
    }

    #[test]
    fn test_parse_list() {
        // Test with extra whitespace
        let vals = parse("(  1   2 )").unwrap();
        let val = &vals[0];
        if let Value::List(v) = val {
            assert_eq!(v.len(), 2);
            assert_eq!(v[0], Value::Integer(1));
            assert_eq!(v[1], Value::Integer(2));
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn test_parse_nested() {
        let vals = parse("(+ 1 (* 2 3))").unwrap();
        let val = &vals[0];
        if let Value::List(v) = val {
            assert_eq!(v.len(), 3);
            assert_eq!(v[0], Value::Symbol("+".to_string()));
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn test_parse_vector() {
        let vals = parse("[1 2 3]").unwrap();
        let val = &vals[0];
        if let Value::Vector(v) = val {
            assert_eq!(v.len(), 3);
            assert_eq!(v[0], Value::Integer(1));
            assert_eq!(v[1], Value::Integer(2));
            assert_eq!(v[2], Value::Integer(3));
        } else {
            panic!("Expected vector");
        }
    }

    #[test]
    fn test_parse_nested_vector() {
        let vals = parse("[1 (2 3) [4 5]]").unwrap();
        let val = &vals[0];
        if let Value::Vector(v) = val {
            assert_eq!(v.len(), 3);
            assert_eq!(v[0], Value::Integer(1));
            if let Value::List(l) = &v[1] {
                assert_eq!(l.len(), 2);
            } else {
                panic!("Expected list nested in vector");
            }
            if let Value::Vector(vec) = &v[2] {
                assert_eq!(vec.len(), 2);
            } else {
                panic!("Expected vector nested in vector");
            }
        } else {
            panic!("Expected vector");
        }
    }

    #[test]
    fn test_parse_map() {
        let vals = parse("{:a 1 :b 2}").unwrap();
        let val = &vals[0];
        if let Value::Map(m) = val {
            assert_eq!(m.len(), 2);
            assert_eq!(
                m.get(&Value::Keyword("a".to_string())),
                Some(&Value::Integer(1))
            );
            assert_eq!(
                m.get(&Value::Keyword("b".to_string())),
                Some(&Value::Integer(2))
            );
        } else {
            panic!("Expected map");
        }
    }

    #[test]
    fn test_parse_map_nested() {
        let vals = parse("{:a {1 2}}").unwrap();
        let val = &vals[0];
        if let Value::Map(m) = val {
            assert_eq!(m.len(), 1);
            let inner = m.get(&Value::Keyword("a".to_string())).unwrap();
            if let Value::Map(m2) = inner {
                assert_eq!(m2.len(), 1);
                assert_eq!(m2.get(&Value::Integer(1)), Some(&Value::Integer(2)));
            } else {
                panic!("Expected inner map");
            }
        } else {
            panic!("Expected map");
        }
    }

    #[test]
    fn test_parse_map_odd_elements() {
        let res = parse("{:a 1 :b}");
        assert!(res.is_err());
    }

    #[test]
    fn test_parse_integer_literal_overflow_is_error() {
        // An i64-overflowing integer literal must become a parse error,
        // never an unwrap panic (regression for echo 999...9 | dlisp file).
        assert!(parse("99999999999999999999999").is_err());
        assert!(parse("-99999999999999999999999").is_err());
        // i64 boundary values must keep parsing successfully.
        assert_eq!(
            parse("9223372036854775807").unwrap()[0],
            Value::Integer(i64::MAX)
        );
        assert_eq!(
            parse("-9223372036854775808").unwrap()[0],
            Value::Integer(i64::MIN)
        );
    }

    #[test]
    fn test_parse_excessive_nesting_is_error() {
        // Nesting past MAX_EXPRESSION_NESTING must be rejected with a tidy
        // parse error instead of exhausting the stack (a 65k-deep tree
        // crashed the CLI before the pre-scan existed).
        let src = format!("{}1{}", "(".repeat(10_000), ")".repeat(10_000));
        assert!(parse(&src).is_err());
    }

    #[test]
    fn test_parse_nesting_at_limit_still_parses() {
        // Depth exactly equal to MAX_EXPRESSION_NESTING must keep parsing.
        // Built and dropped in a big-stack thread: the deeply recursive
        // parser/Value drop needs far more than a 2 MiB test thread.
        let handle = std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let src = format!(
                    "{}1{}",
                    "(".repeat(MAX_EXPRESSION_NESTING),
                    ")".repeat(MAX_EXPRESSION_NESTING)
                );
                assert!(parse(&src).is_ok());
            })
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn test_parse_backquote_unquote() {
        let vals = parse("`a").unwrap();
        assert_eq!(
            vals[0],
            Value::List(vec![
                Value::Symbol("backquote".to_string()),
                Value::Symbol("a".to_string())
            ])
        );

        let vals = parse(",a").unwrap();
        assert_eq!(
            vals[0],
            Value::List(vec![
                Value::Symbol("unquote".to_string()),
                Value::Symbol("a".to_string())
            ])
        );

        let vals = parse(",@a").unwrap();
        assert_eq!(
            vals[0],
            Value::List(vec![
                Value::Symbol("unquote-splicing".to_string()),
                Value::Symbol("a".to_string())
            ])
        );

        let vals = parse("`(1 ,2 ,@3)").unwrap();
        if let Value::List(v) = &vals[0] {
            assert_eq!(v.len(), 2);
            assert_eq!(v[0], Value::Symbol("backquote".to_string()));
            if let Value::List(inner) = &v[1] {
                assert_eq!(inner.len(), 3);
                assert_eq!(inner[0], Value::Integer(1));
                assert_eq!(
                    inner[1],
                    Value::List(vec![
                        Value::Symbol("unquote".to_string()),
                        Value::Integer(2)
                    ])
                );
                assert_eq!(
                    inner[2],
                    Value::List(vec![
                        Value::Symbol("unquote-splicing".to_string()),
                        Value::Integer(3)
                    ])
                );
            } else {
                panic!("Expected list for backquoted form");
            }
        } else {
            panic!("Expected list for backquote");
        }
    }
}
