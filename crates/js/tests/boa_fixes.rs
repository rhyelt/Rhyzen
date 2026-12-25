//! Regressions for fixes to the vendored JavaScript engine.

use boa_engine::{Context, Source};

fn eval(source: &str) -> String {
    Context::default().eval(Source::from_bytes(source)).map_or_else(|e| format!("error: {e}"), |v| v.display().to_string())
}

#[test]
fn nested_arrows_keep_this() {
    assert_eq!(eval("class U{y=1;f(){return (()=>()=>this.y)()()}} new U().f()"), "1");
    assert_eq!(eval("class U{#y=1;f(e){return [e].map(t=>()=>this.#y)[0]()}} new U().f(2)"), "1");
}

#[test]
fn power_of_not_a_number_is_not_a_number() {
    assert_eq!(eval("[1**NaN, 1**Infinity].join()"), "\"NaN,NaN\"");
}

#[test]
fn legacy_string_methods_exist() {
    assert_eq!(eval("'rhyzen'.substr(2, 3)"), "\"yze\"");
}
