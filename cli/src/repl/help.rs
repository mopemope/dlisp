use dlisp_core::{ast::Value, environment::Environment, forms::registry::FormRegistry};
use rustyline::{
    completion::Completer, highlight::Highlighter, hint::Hinter, validate::Validator, Context,
    Helper,
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

pub(super) struct ReplHelper {
    env: Rc<RefCell<Environment>>,
    forms: BTreeSet<String>,
    builtins: HashMap<String, Value>,
    pub continuation: bool,
}

impl ReplHelper {
    pub fn new(env: Rc<RefCell<Environment>>, registry: &FormRegistry) -> Self {
        // Capture the original native bindings for aliases and rebinding.
        let builtins = env
            .borrow()
            .values
            .iter()
            .filter(|(_, value)| matches!(value, Value::NativeFunc(_)))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        // defmacro and backquote are handled directly by the evaluator.
        let forms = registry
            .names()
            .chain(["defmacro", "backquote"])
            .map(str::to_owned)
            .collect();
        Self {
            env,
            forms,
            builtins,
            continuation: false,
        }
    }

    fn names(&self, matches: impl Fn(&str) -> bool) -> Vec<String> {
        let env = self.env.borrow();
        let mut names: Vec<_> = self
            .forms
            .iter()
            .chain(env.values.keys())
            .filter(|name| matches(name))
            .cloned()
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    pub fn command(&self, line: &str) -> Option<String> {
        if self.continuation || line.contains(['\n', '\r']) {
            return None;
        }
        let mut words = line.split_whitespace();
        let cmd = words.next()?;
        match (cmd, words.next(), words.next()) {
            (r"\doc", Some(name), None) => Some(self.doc(name)),
            (r"\apropos", Some(text), None) => {
                let names = self.names(|name| name.contains(text));
                Some(if names.is_empty() {
                    format!("No matches: {text}")
                } else {
                    names.join("\n")
                })
            }
            (r"\doc", ..) => Some(r"Usage: \doc NAME".into()),
            (r"\apropos", ..) => Some(r"Usage: \apropos TEXT".into()),
            _ => None,
        }
    }

    fn doc(&self, name: &str) -> String {
        let env = self.env.borrow();
        let binding = env.values.get(name);
        // Macro expansion precedes special form dispatch except for forms
        // with custom expansion rules.
        let expands_macro = matches!(binding, Some(Value::Macro { .. }))
            && !matches!(
                name,
                "quote"
                    | "backquote"
                    | "let"
                    | "let*"
                    | "defun"
                    | "defmacro"
                    | "lambda"
                    | "import"
                    | "export"
            );
        if self.forms.contains(name) && !expands_macro {
            return signature("special form", name, usage(name));
        }
        match binding {
            Some(
                Value::UserFunc {
                    args, rest_param, ..
                }
                | Value::Macro {
                    args, rest_param, ..
                },
            ) => {
                let kind = if expands_macro { "macro" } else { "function" };
                let mut params = args.clone();
                if let Some(rest) = rest_param {
                    params.extend(["&rest".into(), rest.clone()]);
                }
                signature(kind, name, &params.join(" "))
            }
            Some(value @ Value::NativeFunc(_)) => {
                let original = self.builtins.iter().find(|(_, f)| *f == value);
                signature(
                    "builtin",
                    name,
                    original.map_or("...", |(key, _)| usage(key)),
                )
            }
            Some(_) => format!("variable: {name}"),
            None => format!("No binding: {name}"),
        }
    }
}

fn signature(kind: &str, name: &str, params: &str) -> String {
    let space = if params.is_empty() { "" } else { " " };
    format!("{kind}: ({name}{space}{params})")
}

// Display metadata only. Availability always comes from the live session.
fn usage(name: &str) -> &'static str {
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
        "apply" => "f args... coll",
        "load" | "read-file" | "delete-file" | "file-exists?" | "is-dir?" | "is-file?"
        | "set-cwd" | "list-dir" => "path",
        "require" => "module",
        "import" => r#""local-file" :as alias"#,
        "export" => "name ...",
        "map" | "map-indexed" | "for-each" => "f coll",
        "filter" | "some" | "every" | "find" => "predicate coll",
        "reduce" => "f init coll",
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
        "tcp-listen" => "address",
        "http-alt-svc" => "client",
        "tls-listen" | "http3-listen" | "https-listen" => {
            "address cert-file key-file [client-ca-file]"
        }
        "tcp-local-addr" | "tcp-accept" => "listener",
        "tcp-read-line" => "client",
        "http-read-line" => "client [mode]",
        "http-draining" | "http-read-chunks" => "client",
        "http-settings" => "listener mode connections workers io handshake idle stream grace path [request-ms] | client fallback",
        "http-pool" => "service operation",
        "http-cancel" => "handle operation [ms] | token milliseconds",
        "http-timeouts" => "listener io-ms handshake-ms idle-ms stream-ms shutdown-ms",
        "http-shutdown" => "listener [signals]",
        "http-negotiate" => "client [stream-target]",
        "http2-next" => "client [mode]",
        "http-body-open" => "client framing",
        "http-body-next" => "stream [mode]",
        "http-stream-open" => "client",
        "http-stream-write" => "output data",
        "websocket-open" => "client key [mode [selected offered extensions]]",
        "websocket-read-part" => "ws",
        "websocket-write-part" => "ws kind bytes boundary",
        "websocket-read" => "ws",
        "websocket-write" => "ws data",
        "http2-reply" => "client status parts",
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
        "args" | "script-args" | "read-line" | "read-stdin" | "cwd" | "chan" => "",
        "car" | "first" | "cdr" | "rest" => "list",
        "cons" => "item list",
        "append" | "zip" => "collections...",
        "reverse" | "sort" | "last" | "butlast" | "flatten" | "count" => "coll",
        "take" | "drop" => "n coll",
        "nth" => "coll index",
        "conj" => "vector item ...",
        "hash-map" => "key value ...",
        "assoc" => "map key value ...",
        "dissoc" => "map keys...",
        "get" => "coll key [default]",
        "keys" | "vals" => "map",
        "contains?" => "map key",
        "merge" => "maps...",
        "select-keys" => "map keys",
        "string-length" | "string-upper" | "string-lower" | "string-trim" | "string-trim-left"
        | "string-trim-right" | "string->number" | "json-parse" => "text",
        "substring" => "text start end",
        "string-append" => "strings...",
        "string-split" => "text separator",
        "string-replace" => "text from to",
        "string-starts-with?" | "string-ends-with?" | "string-contains?" | "string-index-of" => {
            "text pattern"
        }
        "char-at" => "text index",
        "gensym" => "[prefix]",
        "send" => "channel value",
        "recv" | "try-recv" | "close" => "channel",
        "deref" => "atom",
        "reset!" => "atom value",
        "not" | "json-stringify" | "type-of" | "atom" | "throw" | "error-value" => "value",
        _ if name.ends_with('?') => "value",
        _ => "...",
    }
}

impl Helper for ReplHelper {}
impl Highlighter for ReplHelper {}
impl Validator for ReplHelper {}
impl Hinter for ReplHelper {
    type Hint = String;
}

impl Completer for ReplHelper {
    type Candidate = String;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<String>)> {
        let none = || Ok((pos, Vec::new()));
        if self.continuation || !line.is_char_boundary(pos) {
            return none();
        }
        // Rustyline replaces only the text to the left of the cursor.
        // Do not append a second copy of an existing symbol suffix.
        let delimiter = |c: char| c.is_whitespace() || "()[]{}'\"`;,".contains(c);
        if line[pos..].chars().next().is_some_and(|ch| !delimiter(ch)) {
            return none();
        }
        let before = &line[..pos];
        let trimmed = before.trim_start();
        if trimmed.starts_with('\\') && !trimmed.contains(char::is_whitespace) {
            let commands = [r"\apropos", r"\doc"]
                .into_iter()
                .filter(|cmd| cmd.starts_with(trimmed))
                .map(str::to_owned)
                .collect();
            return Ok((pos - trimmed.len(), commands));
        }

        // The reader treats backslashes literally inside strings. A comment
        // ends at a newline, including one pasted into a single editor buffer.
        let mut string = false;
        let mut comment = false;
        let mut start = 0;
        for (i, ch) in before.char_indices() {
            if comment {
                comment = ch != '\n';
            } else if ch == '"' {
                string = !string;
            } else if !string && ch == ';' {
                comment = true;
            }
            if delimiter(ch) || (ch == '@' && before[..i].ends_with(',')) {
                start = i + ch.len_utf8();
            }
        }
        let prefix = &before[start..];
        if comment || string || prefix.is_empty() || prefix.starts_with(':') {
            return none();
        }
        Ok((start, self.names(|name| name.starts_with(prefix))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlisp_core::{
        interpreter::{default_env, Interpreter},
        parser::parse,
    };
    use rustyline::history::DefaultHistory;

    fn complete(helper: &ReplHelper, line: &str) -> (usize, Vec<String>) {
        helper
            .complete(line, line.len(), &Context::new(&DefaultHistory::new()))
            .unwrap()
    }

    #[tokio::test]
    async fn completion_tracks_the_session_and_never_runs_input() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let helper = ReplHelper::new(env.clone(), &interpreter.forms);
        assert_eq!(helper.doc("backquote"), "special form: (backquote form)");
        assert_eq!(complete(&helper, "(backq").1, ["backquote"]);
        assert_eq!(complete(&helper, "(map-i"), (1, vec!["map-indexed".into()]));
        assert_eq!(
            complete(&helper, r"\doc json-p"),
            (5, vec!["json-parse".into()])
        );
        assert_eq!(complete(&helper, r"\ap"), (0, vec![r"\apropos".into()]));
        assert!(complete(&helper, "(require \"core\") (interle")
            .1
            .is_empty());
        assert!(env.borrow().loaded_modules.is_empty());
        for form in
            parse("(require \"core\") (defun 猫函数 () (throw 1)) (defvar 猫変数 1)").unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        assert_eq!(complete(&helper, "(interle").1, ["interleave"]);
        assert_eq!(
            complete(&helper, "(list 猫"),
            (6, vec!["猫函数".into(), "猫変数".into()])
        );
        assert!(complete(&helper, "(->").1.contains(&"->>".to_string()));
        assert_eq!(helper.doc("猫変数"), "variable: 猫変数");
    }

    #[test]
    fn completion_observes_reader_context_and_cursor() {
        let interpreter = Interpreter::new();
        let mut helper = ReplHelper::new(default_env(), &interpreter.forms);
        for line in [
            "(print \"map-i",
            "; \"map-i",
            "(:map-i",
            "(list \";\" ; map-i",
        ] {
            assert!(complete(&helper, line).1.is_empty());
        }
        let ctx_history = DefaultHistory::new();
        let line = "(list \"猫;\" (map-i))";
        let pos = line.find(')').unwrap();
        assert_eq!(
            helper
                .complete(line, pos, &Context::new(&ctx_history))
                .unwrap(),
            (pos - 5, vec!["map-indexed".into()])
        );
        assert!(helper
            .complete("json-parse", 6, &Context::new(&ctx_history))
            .unwrap()
            .1
            .is_empty());
        assert_eq!(
            complete(&helper, ",@map-i"),
            (2, vec!["map-indexed".into()])
        );
        helper.continuation = true;
        assert!(complete(&helper, r"\doc map-i").1.is_empty());
        assert!(complete(&helper, "(map-i").1.is_empty());
    }

    #[test]
    fn registered_names_have_usage() {
        let interpreter = Interpreter::new();
        let helper = ReplHelper::new(default_env(), &interpreter.forms);
        for name in helper.names(|_| true) {
            assert_ne!(usage(&name), "...", "{name}");
        }
    }
}
