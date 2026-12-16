use dlisp_core::parser::{
    format_source, parse,
    tokens::{Kind, tokens},
};

fn significant(source: &str) -> Vec<(Kind, &str)> {
    tokens(source)
        .filter(|t| t.kind != Kind::Whitespace)
        .map(|t| (t.kind, t.text))
        .collect()
}

fn checked(source: &str) -> String {
    let formatted = format_source("input.lisp", source).unwrap();
    assert_eq!(
        format_source("output.lisp", &formatted).unwrap(),
        formatted,
        "{source:?}"
    );
    assert_eq!(significant(source), significant(&formatted), "{source:?}");
    assert_eq!(
        parse(source).unwrap(),
        parse(&formatted).unwrap(),
        "{source:?}"
    );
    formatted
}

#[test]
fn layout_keeps_comments_duplicate_keys_and_literal_spelling() {
    assert_eq!(
        checked(
            " \t; 日本語  \n\n\n( defun  foo ( x )\n( print   {:k  001 :k -1.20} ) ; end  \n\t[ x  (  ) ]\n ) (foo  2)  "
        ),
        "; 日本語  \n\n(defun foo (x)\n  (print {:k 001 :k -1.20}) ; end  \n  [x ()]\n)\n(foo 2)\n"
    );
    assert_eq!(
        checked("  (print  \"; [\t  \r\n   ]\n猫\0\"  )\r\n ; end\r\n"),
        "(print \"; [\t  \r\n   ]\n猫\0\")\r\n; end\r\n"
    );
    assert_eq!(checked("  ; only\n\n"), "; only\n");
    assert_eq!(checked("  \n\t"), "");
}

#[test]
fn prefixes_keep_their_operands_without_forming_new_splices() {
    assert_eq!(
        checked("` ( a ,  x ,@  xs ,  @xs , @ ' [ ] )"),
        "`(a ,x ,@xs , @xs , @ '[])\n"
    );
    assert_eq!(
        checked("'  ; ]\n(foo)\n,  ; comma\n @x"),
        "' ; ]\n(foo)\n, ; comma\n@x\n"
    );
    for prefix in ["'", "`", ",", ",@"] {
        for sep in ["", "  ", "\n", " ; hi\n  "] {
            checked(&format!("({prefix}{sep}猫)"));
        }
    }
    for src in [
        "1.2:ok 0.25-3 01.2猫",
        "(:a()[1]{}\"s\"\"t\")",
        "'` , ,@ x",
        "(;hello\n)",
        " ;tail\r",
        ";a\r\r\n;z",
        "foo-123456789123456789123456789",
    ] {
        checked(src);
    }
}

#[test]
fn invalid_source_is_rejected_before_output() {
    for source in [
        "(ok)\n[",
        "{:a 1 :a}",
        ",@ ; eof",
        "\"open",
        "1.2.",
        "9223372036854775808",
    ] {
        let err = format_source("bad.lisp", source).unwrap_err();
        assert!(
            err.contains("bad.lisp:") && err.contains("Parse Error"),
            "{err}"
        );
    }
}

#[test]
fn bundled_libraries_keep_their_syntax() {
    checked(include_str!("../../stdlib/src/core.lisp"));
    checked(include_str!("../../stdlib/src/test.lisp"));
}
