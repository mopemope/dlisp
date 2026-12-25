pub fn get_module(name: &str) -> Option<&'static str> {
    match name {
        "core" => Some(include_str!("core.lisp")),
        "http" => Some(include_str!("http.lisp")),
        "test" => Some(include_str!("test.lisp")),
        _ => None,
    }
}

pub fn module_names() -> &'static [&'static str] {
    &["core", "test", "http"]
}
