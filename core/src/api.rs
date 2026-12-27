//! Machine-readable catalog. Never execute a module or a user example to inspect it.
use crate::{
    ast::Value,
    codegen::COMPILED_BUILTINS,
    forms::{defun::is_codegen_special_form, registry::standard_registry},
    interpreter::default_env,
    parser::parse,
};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

// Display metadata only. Availability always comes from the live session.
pub fn usage(name: &str) -> &'static str {
    match name {
        "defun" | "defmacro" => "name (params...) body...",
        "lambda" => "(params...) body...",
        "defvar" => "name [init [doc-string]]",
        "setq" => "name value ...",
        "let" | "let*" => "((name value) ...) body...",
        "if" => "condition then [else]",
        "cond" => "(test body...) ...",
        "and" | "or" | "progn" | "do" => "forms...",
        "spawn" => "f args...",
        "when" | "unless" | "while" => "condition body...",
        "dotimes" => "(name count) body...",
        "dolist" => "(name coll) body...",
        "loop" => "[name init ...] body...",
        "recur" | "print" | "println" | "print-str" | "eprintln" | "str" | "list" | "vector" => {
            "values..."
        }
        "eval" | "macroexpand" | "quote" | "backquote" => "form",
        "sort-by" => "key-fn coll",
        "apply" | "txn-apply" => "f args... coll",
        "load" | "read-file" | "delete-file" | "file-exists?" | "is-dir?" | "is-file?"
        | "set-cwd" | "list-dir" => "path",
        "require" => "module",
        "import" => r#""local-file" :as alias"#,
        "export" => "name ...",
        "map" | "map-indexed" | "for-each" => "f coll",
        "filter" | "some" | "every" | "find" => "predicate coll",
        "reduce" => "f init coll",
        "reduce-json-lines" | "reduce-csv" | "reduce-tsv" => "f init path",
        "map-json-lines" | "map-csv" | "map-tsv" => "f input output",
        "filter-json-lines" | "filter-csv" | "filter-tsv" => "pred input output",
        "generate-json-lines" | "generate-csv" | "generate-tsv" => "f count output",
        "update" => "map key f args...",
        "map-keys" | "map-vals" => "f map",
        "try" => "body... (catch name handler...)",
        "+" | "*" => "numbers...",
        "-" | "max" | "min" => "number numbers...",
        "/" => "number divisor ...",
        ">" | ">=" | "<" | "<=" | "=" | "/=" | "%" | "mod" => "a b",
        "abs" | "number->string" => "number",
        "pow" => "base exponent",
        "format" => "template values...",
        "write-file" => "path text",
        "convert-records" => {
            "from to input output [:header] [:filter predicate] [:cast column type]... [:transform column f]... [:compute name-or-append f]... [:columns selectors] [:rename names]"
        }
        "tcp-listen" => "address",
        "http-alt-svc" => "client",
        "tls-listen" | "http3-listen" | "https-listen" => {
            "address cert-file key-file [client-ca-file]"
        }
        "tcp-local-addr" | "tcp-accept" => "listener",
        "tcp-read-line" => "client",
        "http-read-line" => "client [mode]",
        "http-draining" | "http-read-chunks" => "client",
        "http-settings" => {
            "listener mode connections workers io handshake idle stream grace path [request-ms [native-workers]] | client fallback | native-workers [limit]"
        }
        "http-pool" => "service operation",
        "http-cancel" => "handle operation [ms] | token milliseconds",
        "http-timeouts" => "listener io-ms handshake-ms idle-ms stream-ms shutdown-ms",
        "http-shutdown" => "listener [signals]",
        "http-negotiate" => "client [stream-target]",
        "http2-next" => "client [mode]",
        "http-body-open" => "client framing",
        "http-body-next" => "stream [mode]",
        "http-stream-open" => "client",
        "http-stream-write" => "output [data]",
        "websocket-open" => "client key [mode [selected offered extensions]]",
        "websocket-read-part" => "ws",
        "websocket-write-part" => "ws kind bytes boundary",
        "websocket-read" => "ws",
        "websocket-write" => "ws data",
        "http2-reply" => "client status parts [headers]",
        "http-write-chunk" => "client data",
        "tcp-read-bytes" => "client length",
        "tcp-write-bytes" => "client bytes",
        "tcp-write" | "tcp-write-line" => "client text",
        "tcp-close" => "handle",
        "string-byte-length" => "text",
        "sh" | "exec" => "command args...",
        "getenv" => "name",
        "setenv" => "name value",
        "exit" => "[code]",
        "sleep" => "milliseconds",
        "args" | "script-args" | "read-line" | "read-stdin" | "cwd" | "monotonic-ms"
        | "unix-ms" | "gc-root-count" => "",
        "chan" => "[capacity]",
        "try-send" => "channel value",
        "send-timeout" => "channel value milliseconds",
        "recv-timeout" => "channel milliseconds",
        "select" => "channels milliseconds",
        "chan-count" => "channel",
        "utf8-encode" => "text",
        "utf8-decode" => "bytes",
        "deadline-ms" => "milliseconds",
        "remaining-ms" => "deadline",
        "task" => "f args...",
        "task-timeout" => "milliseconds f args...",
        "await" | "cancel" | "task-status" => "task",
        "join" => "task [milliseconds]",
        "tcp-connect" => "address timeout-ms",
        "db-open" => "path",
        "db-close" => "db",
        "db-query" | "db-execute" => "db sql params",
        "db-transaction" => "db statements",
        "http-fetch" => "url options",
        "http-format-headers" => "headers [default-content-type]",
        "car" | "first" | "cdr" | "rest" => "list",
        "cons" => "item list",
        "append" | "zip" => "collections...",
        "reverse" | "sort" | "last" | "butlast" | "flatten" | "count" => "coll",
        "take" | "drop" => "n coll",
        "nth" => "coll index",
        "conj" => "coll item ...",
        "hash-map" => "key value ...",
        "assoc" => "map key value ...",
        "dissoc" => "map keys...",
        "get" => "coll key [default]",
        "keys" | "vals" => "map",
        "contains?" => "coll key",
        "merge" => "maps...",
        "select-keys" => "map keys",
        "string-length" | "string-upper" | "string-lower" | "string-trim" | "string-trim-left"
        | "string-trim-right" | "string->number" | "json-parse" => "text",
        "substring" => "text start end",
        "string-append" => "strings...",
        "string-lines" | "string-split-whitespace" => "text",
        "string-split" | "string-split-once" => "text separator",
        "string-strip-prefix" => "text prefix",
        "string-strip-suffix" => "text suffix",
        "path-join" => "path parts...",
        "path-parent" | "path-name" | "path-stem" | "path-extension" | "path-absolute?" => "path",
        "string-replace" => "text from to",
        "string-starts-with?" | "string-ends-with?" | "string-contains?" | "string-index-of" => {
            "text pattern"
        }
        "char-at" => "text index",
        "gensym" => "[prefix]",
        "send" => "channel value",
        "recv" | "try-recv" | "close" => "channel",
        "deref" => "cell",
        "ref" | "ref?" | "set?" => "value",
        "set" => "coll",
        "hash-set" => "items...",
        "disj" => "set items...",
        "set-items" => "set",
        "txn-snapshot" => "cells",
        "txn-commit!" => "cells versions values",
        "reset!" => "atom value",
        "not" | "json-stringify" | "type-of" | "atom" | "throw" | "error-value" => "value",
        _ if name.ends_with('?') => "value",
        _ => "...",
    }
}

fn descriptions(text: &str) -> BTreeMap<String, (&str, String)> {
    let mut descriptions = BTreeMap::new();
    for line in text
        .lines()
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let mut fields = line.splitn(3, '|');
        let names = fields.next().unwrap();
        let returns = fields.next().unwrap();
        let example = fields.next().unwrap();
        for name in names.split(',') {
            let prev = descriptions.insert(name.to_string(), (returns, example.replace('$', name)));
            assert!(prev.is_none(), "duplicate description {name}");
        }
    }
    descriptions
}

pub fn catalog() -> BTreeMap<String, Json> {
    let mut entries = BTreeMap::new();
    let mut docs = descriptions(include_str!("api.txt"));
    let registry = standard_registry();
    let env = default_env();
    let env = env.borrow();
    let builtins = env
        .values
        .iter()
        .filter_map(|(name, v)| matches!(v, Value::NativeFunc(_)).then_some(name.as_str()));
    for name in registry.names().chain(["defmacro"]).chain(builtins) {
        let form = registry.get(name).is_some() || name == "defmacro";
        let args: Vec<_> = usage(name).split_whitespace().collect();
        let (returns, example) = docs
            .remove(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        let compiled = if form {
            is_codegen_special_form(name)
        } else {
            COMPILED_BUILTINS.contains(&name)
        };
        let top = matches!(name, "defun" | "defmacro" | "require" | "import" | "export");
        let callable = dlisp_runtime::builtin_values::id(name).is_some()
            || matches!(name, "json-parse" | "json-stringify");
        entries.insert(
            name.to_string(),
            json!({
                "name": name,"kind": if form {"special-form"} else {"builtin"},"module":null,
                "arguments":args,"returns":returns,"example":example,
                "interpreter":true,"jit":compiled,"aot":compiled || top,"top_level":top,
                "compiled_function_value":callable
            }),
        );
    }
    assert!(docs.is_empty(), "unregistered names: {:?}", docs.keys());
    let mut library = descriptions(include_str!("stdlib_api.txt"));
    for module in dlisp_stdlib::module_names() {
        for form in parse(dlisp_stdlib::get_module(module).unwrap()).unwrap() {
            let Value::List(items) = form else { continue };
            let [
                Value::Symbol(op),
                Value::Symbol(name),
                Value::List(params),
                ..,
            ] = items.as_slice()
            else {
                continue;
            };
            if !matches!(op.as_str(), "defun" | "defmacro") {
                continue;
            }
            let Some((returns, example)) = library.remove(name) else {
                continue;
            };
            let is_macro = op == "defmacro";
            let args: Vec<_> = params.iter().map(ToString::to_string).collect();
            // Declarations and operations on the module's shared registries
            // require global slots, which are available in AOT and the evaluator.
            let top = matches!(name.as_str(), "defprotocol" | "defmulti" | "defmethod");
            let global = top
                || matches!(
                    name.as_str(),
                    "methods"
                        | "get-method"
                        | "remove-method"
                        | "prefer-method"
                        | "derive"
                        | "underive"
                        | "isa?"
                );
            let entry = json!({
                "name":name,"module":module,"kind":if is_macro {"macro"}else{"function"},
                "arguments":args,"returns":returns,"example":example,
                "interpreter":true,"jit":!global,"aot":true,"top_level":top,
                "compiled_function_value":!is_macro
            });
            // Keep the default signature discoverable before require.
            if let Some(base) = entries.get_mut(name) {
                base["extensions"] = json!([entry]);
            } else {
                entries.insert(name.clone(), entry);
            }
        }
    }
    assert!(
        library.is_empty(),
        "missing definitions: {:?}",
        library.keys()
    );
    entries
}

#[test]
fn catalog_examples_are_single_forms() {
    for (name, item) in catalog() {
        let forms = parse(item["example"].as_str().unwrap()).unwrap_or_else(|_| panic!("{name}"));
        assert_eq!(forms.len(), 1, "{name}");
    }
}
