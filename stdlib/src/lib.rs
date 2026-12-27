pub fn get_module(name: &str) -> Option<&'static str> {
    match name {
        "core" => Some(include_str!("core.lisp")),
        "clojure" => Some(include_str!("clojure.lisp")),
        "http" => Some(include_str!("http.lisp")),
        "db" => Some(include_str!("db.lisp")),
        "cluster" => Some(include_str!("cluster.lisp")),
        "supervisor" => Some(include_str!("supervisor.lisp")),
        "test" => Some(include_str!("test.lisp")),
        _ => None,
    }
}

pub fn module_names() -> &'static [&'static str] {
    &[
        "core",
        "clojure",
        "test",
        "http",
        "db",
        "supervisor",
        "cluster",
    ]
}
