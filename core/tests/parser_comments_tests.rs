use dlisp_core::ast::Value;
use dlisp_core::parser::parse;

#[test]
fn test_parse_comments() {
    assert!(parse(" ; a comment with ] and \"").unwrap().is_empty());

    // Comment on its own line
    let src = "
        ; this is a comment
        (print 1)";
    let vals = parse(src).unwrap();
    assert_eq!(vals.len(), 1);
    if let Value::List(v) = &vals[0] {
        assert_eq!(v[0], Value::Symbol("print".to_string()));
    }

    // Inline comment
    let src2 = "(print 2) ; inline comment";
    let vals2 = parse(src2).unwrap();
    assert_eq!(vals2.len(), 1);

    // Comment between items
    let src3 = "(+ 1 ; comment\n 2)";
    let vals3 = parse(src3).unwrap();
    let list = &vals3[0];
    if let Value::List(v) = list {
        assert_eq!(v.len(), 3); // +, 1, 2
    }
}

#[test]
fn test_reader_prefixes_continue_across_whitespace_and_comments() {
    for prefix in ["'", "`", ",", ",@"] {
        let expected = parse(&format!("{prefix}(a)")).unwrap();
        for separator in ["\n  ", "\n ; comment with ] and \"\n  "] {
            assert_eq!(parse(&format!("{prefix}{separator}(a)")).unwrap(), expected);
        }
    }
}

#[test]
fn test_unquote_splicing_prefix_requires_an_operand() {
    for source in [",@", ",@\n ; comment with ]", "',@"] {
        let errors = parse(source).unwrap_err();
        assert_eq!(errors[0].span().start, source.len(), "{source:?}");
        assert_eq!(errors[0].found(), None, "{source:?}");
    }
    assert_eq!(parse(", @").unwrap(), parse("(unquote @)").unwrap());
}

#[test]
fn test_comments_in_empty_collections() {
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        let expected = parse(&format!("{open}{close}")).unwrap();
        assert_eq!(parse(&format!("{open}\n {close}")).unwrap(), expected);
        assert_eq!(
            parse(&format!("{open} ; comment with {close}\n {close}")).unwrap(),
            expected
        );
    }
}

#[test]
fn located_forms_share_one_snapshot_and_keep_byte_ranges_outside_values() {
    use dlisp_core::parser::parse_with_source;
    let input = "; 猫\r\n  (print 1) ; first\n' ; prefix\n  猫 ; trailing\n  (print 1)";
    let forms = parse_with_source("<repl>", input).unwrap();
    let plain = parse(input).unwrap();
    assert_eq!(forms.len(), 3);
    for ((form, expected), text) in
        forms
            .iter()
            .zip(plain)
            .zip(["(print 1)", "' ; prefix\n  猫", "(print 1)"])
    {
        assert_eq!(form.value, expected);
        assert_eq!(&input[form.span.range.clone()], text);
        assert_eq!(form.span.source_id, forms[0].span.source_id);
    }
    assert_ne!(forms[0].span.range, forms[2].span.range);
    let next = parse_with_source("<repl>", input).unwrap();
    assert_ne!(forms[0].span.source_id, next[0].span.source_id);
}

#[test]
fn set_reader_preserves_element_order_and_boundaries() {
    assert_eq!(
        parse("#{1 ; comment\n 2 1} #{}").unwrap(),
        parse("(hash-set 1 2 1) (hash-set)").unwrap()
    );
    assert!(parse("#{1 2").is_err());
    let formatted = dlisp_core::parser::format_source("test", "#{ 1  2 }").unwrap();
    assert_eq!(formatted.trim(), "#{1 2}");
}
