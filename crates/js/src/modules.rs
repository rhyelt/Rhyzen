//! ES modules: resolving, fetching and parsing what `import` names.
//!
//! A module's URL is kept as its path, so that imports resolve against it.

use crate::Shared;
use boa_engine::module::{Module, ModuleLoader, ModuleRequest, Referrer};
use boa_engine::{Context, JsNativeError, JsObject, JsResult, JsString, JsValue, Source, js_string};
use rz_net::{Kind, Request, Url};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

const MAX_MODULES: usize = 512;

type Download = tokio::task::JoinHandle<Result<rz_net::Response, rz_net::Error>>;

/// The script files a module imports statically, found by a quick scan. A
/// string that merely looks like one costs a request and nothing more.
fn imports(source: &str) -> impl Iterator<Item = &str> {
    ["from", "import"].into_iter().flat_map(move |word| {
        source.match_indices(word).filter_map(move |(at, _)| {
            let rest = source[at + word.len()..].trim_start();
            let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let rest = &rest[1..];
            let name = &rest[..rest.find(quote)?];
            let path = name.split(['?', '#']).next()?;
            (name.len() < 500 && (path.ends_with(".js") || path.ends_with(".mjs"))).then_some(name)
        })
    })
}

pub(crate) struct Loader {
    host: Shared,
    /// The same URL must give the same module.
    loaded: RefCell<HashMap<String, Module>>,
    /// Imports already being downloaded.
    ahead: RefCell<HashMap<String, Download>>,
}

fn failed(message: impl Into<String>) -> boa_engine::JsError {
    JsNativeError::typ().with_message(message.into()).into()
}

pub(crate) fn parse(source: &str, url: &str, context: &mut Context) -> JsResult<Module> {
    Module::parse(Source::from_bytes(source).with_path(Path::new(url)), None, context)
}

impl Loader {
    pub fn new(host: Shared) -> Loader {
        Loader { host, loaded: Default::default(), ahead: Default::default() }
    }

    /// Start downloading what the module at `url` imports, all at once. The
    /// linker asks for them one at a time.
    pub fn prefetch(&self, url: &str, source: &str) {
        let Ok(base) = Url::parse(url) else { return };
        let host = self.host.borrow();
        let mut ahead = self.ahead.borrow_mut();
        for specifier in imports(source) {
            let relative = ["./", "../", "/"].iter().any(|p| specifier.starts_with(p));
            let target = host.mapped(specifier).or_else(|| if relative { base.join(specifier).ok() } else { Url::parse(specifier).ok() });
            let Some(target) = target else { continue };
            let key = target.to_string();
            if ahead.len() + self.loaded.borrow().len() >= MAX_MODULES {
                break;
            }
            if ahead.contains_key(&key) || self.loaded.borrow().contains_key(&key) || !host.policy.allows_loaded_script(&host.url, &target, None) {
                continue;
            }
            let fetcher = host.fetcher.clone();
            let request = Request::get(target, Kind::Fetch, Some(host.url.clone()));
            ahead.insert(key, host.tokio.spawn(async move { fetcher.fetch(request).await }));
        }
    }

    /// The URL an import names and its source, subject to the page's policy.
    fn fetch(&self, referrer: &Referrer, specifier: &str) -> JsResult<(Url, Option<String>)> {
        let host = self.host.borrow();
        let base = referrer.path().and_then(|p| p.to_str()).and_then(|p| Url::parse(p).ok()).unwrap_or_else(|| host.url.clone());
        let relative = ["./", "../", "/"].iter().any(|p| specifier.starts_with(p));
        let url = host.mapped(specifier).or_else(|| if relative { base.join(specifier).ok() } else { Url::parse(specifier).ok() });
        let url = url.ok_or_else(|| failed(format!("cannot resolve module {specifier}")))?;
        if self.loaded.borrow().contains_key(url.as_str()) {
            return Ok((url, None));
        }
        if self.loaded.borrow().len() >= MAX_MODULES {
            return Err(failed("too many modules"));
        }
        if !host.policy.allows_loaded_script(&host.url, &url, None) {
            return Err(failed(format!("module blocked: {url}")));
        }
        let started = self.ahead.borrow_mut().remove(url.as_str());
        let fetched = match started {
            Some(task) => host.tokio.block_on(task).unwrap_or(Err(rz_net::Error::Network("download failed".into()))),
            None => host.tokio.block_on(host.fetcher.fetch(Request::get(url.clone(), Kind::Fetch, Some(host.url.clone())))),
        };
        let response = fetched.ok().filter(|r| r.status.is_success()).ok_or_else(|| failed(format!("failed to load module {url}")))?;
        if url.scheme() != "file" && !response.content_type().contains("javascript") {
            return Err(failed(format!("not a script MIME type: {url}")));
        }
        let text = response.text();
        let at = url.to_string();
        drop(host);
        self.prefetch(&at, &text);
        Ok((url, Some(text)))
    }
}

impl ModuleLoader for Loader {
    async fn load_imported_module(self: Rc<Self>, referrer: Referrer, request: ModuleRequest, context: &RefCell<&mut Context>) -> JsResult<Module> {
        let (url, source) = self.fetch(&referrer, &request.specifier().to_std_string_escaped())?;
        let module = match source {
            None => self.loaded.borrow().get(url.as_str()).cloned().ok_or_else(|| failed("module disappeared"))?,
            Some(source) => parse(&source, url.as_str(), &mut context.borrow_mut())?,
        };
        self.loaded.borrow_mut().insert(url.to_string(), module.clone());
        Ok(module)
    }

    fn init_import_meta(self: Rc<Self>, meta: &JsObject, module: &Module, context: &mut Context) {
        if let Some(url) = module.path().and_then(|p| p.to_str()) {
            // A fresh object: defining a property on it cannot fail.
            let _ = meta.set(js_string!("url"), JsValue::from(JsString::from(url)), false, context);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn static_imports_are_found() {
        let source = r#"import{a}from"./a.js";import "./b.mjs";export*from'../c.js?v=1';const s="from";import("./lazy.js")"#;
        let mut found: Vec<_> = super::imports(source).collect();
        found.sort_unstable();
        assert_eq!(found, ["../c.js?v=1", "./a.js", "./b.mjs"]);
    }
}
