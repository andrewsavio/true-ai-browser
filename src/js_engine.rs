//! V8 ownership and the DOM binding for a single isolate thread.

use std::sync::Once;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::dom::{Dom, NodeId, NodeKind};
use crate::{BrowserError, Result};

const BOOTSTRAP: &str = include_str!("dom_bindings.js");
const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
const MAX_BRIDGE_BYTES: usize = 2 * 1024 * 1024;
static V8_INIT: Once = Once::new();

pub(crate) fn initialize() {
    V8_INIT.call_once(|| {
        let platform = v8::new_default_platform(2, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

struct Page {
    dom: Dom,
    url: Url,
    fetch_limit: usize,
    fetches: Vec<(u64, String)>,
}

pub(crate) struct Runtime {
    // The context handle drops before the isolate.
    context: Option<v8::Global<v8::Context>>,
    isolate: Option<v8::OwnedIsolate>,
    script_timeout: Duration,
}

impl Runtime {
    pub(crate) fn new(script_timeout: Duration) -> Self {
        Self {
            context: None,
            isolate: Some(new_isolate()),
            script_timeout,
        }
    }

    #[tracing::instrument(skip_all, name = "browser.create_context")]
    pub(crate) fn load(&mut self, dom: Dom, url: Url, fetch_enabled: bool) -> Result<()> {
        v8::scope!(let scope, self.isolate.as_mut().expect("live isolate"));
        let context = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, context);
        let bridge = v8::Function::new(scope, host_call).ok_or_else(engine_error)?;
        let name = v8::String::new(scope, "__trueAiDom").ok_or_else(engine_error)?;
        let global = context.global(scope);
        if global.set(scope, name.into(), bridge.into()) != Some(true) {
            return Err(engine_error());
        }
        execute(scope, BOOTSTRAP, false)?;
        self.context = Some(v8::Global::new(scope, context));
        scope.set_slot(Page {
            dom,
            url,
            fetch_limit: if fetch_enabled { 16 } else { 0 },
            fetches: Vec::new(),
        });
        Ok(())
    }

    pub(crate) fn take_fetches(&mut self) -> Vec<(u64, String)> {
        self.isolate
            .as_mut()
            .and_then(|isolate| isolate.get_slot_mut::<Page>())
            .map(|page| std::mem::take(&mut page.fetches))
            .unwrap_or_default()
    }

    pub(crate) fn dom(&self) -> Result<&Dom> {
        self.isolate
            .as_ref()
            .expect("live isolate")
            .get_slot::<Page>()
            .map(|page| &page.dom)
            .ok_or_else(|| BrowserError::invalid_input("navigate before accessing the DOM"))
    }

    #[tracing::instrument(skip_all, name = "browser.execute_javascript")]
    pub(crate) fn evaluate(&mut self, source: &str, return_value: bool) -> Result<Option<Value>> {
        if source.len() > MAX_SOURCE_BYTES {
            return Err(BrowserError::invalid_input(
                "JavaScript source exceeds 2 MiB",
            ));
        }
        let context = self
            .context
            .as_ref()
            .ok_or_else(|| BrowserError::invalid_input("navigate before evaluating JavaScript"))?;
        let isolate = self.isolate.as_mut().expect("live isolate");
        let handle = isolate.thread_safe_handle();
        let deadline = self.script_timeout;
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let watchdog = std::thread::Builder::new()
            .name("true-ai-js-deadline".into())
            .spawn(move || {
                if matches!(
                    done_rx.recv_timeout(deadline),
                    Err(RecvTimeoutError::Timeout)
                ) {
                    handle.terminate_execution();
                    true
                } else {
                    false
                }
            })?;
        let result = {
            v8::scope_with_context!(let scope, isolate, context);
            execute(scope, source, return_value)
        };
        let _ = done_tx.send(());
        let timed_out = watchdog.join().unwrap_or(false);
        if timed_out {
            isolate.cancel_terminate_execution();
            let page = isolate.remove_slot::<Page>();
            // Discard the isolate and its microtask queue before the next navigation.
            self.context = None;
            drop(self.isolate.take());
            let mut isolate = new_isolate();
            if let Some(page) = page {
                isolate.set_slot(page);
            }
            self.isolate = Some(isolate);
            return Err(BrowserError::JavaScriptTimeout);
        }
        result
    }
}

fn new_isolate() -> v8::OwnedIsolate {
    let mut isolate = v8::Isolate::new(Default::default());
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    isolate
}

fn execute(scope: &mut v8::PinScope, source: &str, return_value: bool) -> Result<Option<Value>> {
    v8::tc_scope!(let tc, scope);
    let source = v8::String::new(tc, source).ok_or_else(engine_error)?;
    let script = v8::Script::compile(tc, source, None).ok_or_else(|| caught(tc))?;
    let value = script.run(tc).ok_or_else(|| caught(tc))?;
    tc.perform_microtask_checkpoint();
    if tc.has_terminated() || tc.has_caught() {
        return Err(caught(tc));
    }
    if !return_value || value.is_undefined() {
        return Ok(None);
    }
    let json = v8::json::stringify(tc, value).ok_or_else(|| {
        if tc.has_caught() {
            caught(tc)
        } else {
            BrowserError::JavaScript("result is not JSON-serializable".into())
        }
    })?;
    if json.utf8_length(tc) > MAX_BRIDGE_BYTES {
        return Err(BrowserError::JavaScript(
            "serialized result exceeds 2 MiB".into(),
        ));
    }
    Ok(Some(serde_json::from_str(&json.to_rust_string_lossy(tc))?))
}

fn caught(scope: &mut v8::PinnedRef<'_, v8::TryCatch<v8::HandleScope>>) -> BrowserError {
    if scope.has_terminated() {
        return BrowserError::JavaScriptTimeout;
    }
    // Prefer V8's exception message. Converting a thrown object to a string
    // could call user-defined JavaScript.
    let exception = scope
        .message()
        .map(|message| message.get(scope).to_rust_string_lossy(scope))
        .unwrap_or_else(|| "JavaScript execution failed".into());
    BrowserError::JavaScript(exception)
}

fn engine_error() -> BrowserError {
    BrowserError::JavaScript("could not initialize the JavaScript context".into())
}

fn host_call(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut ret: v8::ReturnValue,
) {
    let result = call_dom(scope, args);
    match result {
        Ok(value) => {
            if let Ok(json) = serde_json::to_string(&value)
                && json.len() <= MAX_BRIDGE_BYTES
                && let Some(text) = v8::String::new(scope, &json)
            {
                ret.set(text.into());
                return;
            }
            throw(scope, "DOM result exceeds the bridge limit");
        }
        Err(error) => throw(scope, &error.to_string()),
    }
}

fn throw(scope: &mut v8::PinScope, message: &str) {
    if let Some(message) = v8::String::new(scope, message) {
        let error = v8::Exception::error(scope, message);
        scope.throw_exception(error);
    }
}

fn call_dom(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments) -> Result<Value> {
    let op = v8::Local::<v8::String>::try_from(args.get(0)).map_err(|_| bridge_error())?;
    let input = v8::Local::<v8::String>::try_from(args.get(1)).map_err(|_| bridge_error())?;
    if op.length() > 32 || input.utf8_length(scope) > MAX_BRIDGE_BYTES {
        return Err(bridge_error());
    }
    let op = op.to_rust_string_lossy(scope);
    let args: Vec<Value> = serde_json::from_str(&input.to_rust_string_lossy(scope))?;
    let page = scope.get_slot_mut::<Page>().ok_or_else(bridge_error)?;
    let dom = &mut page.dom;
    let node = |index: usize| {
        args.get(index)
            .and_then(Value::as_u64)
            .and_then(|id| usize::try_from(id).ok())
            .ok_or_else(bridge_error)
    };
    let text = |index: usize| {
        args.get(index)
            .and_then(Value::as_str)
            .ok_or_else(bridge_error)
    };
    match op.as_str() {
        "url" => Ok(json!(page.url.as_str())),
        "queueFetch" => {
            let reference = text(1)?;
            if page.fetch_limit == 0 || reference.len() > 4096 {
                return Ok(json!(false));
            }
            let id = args
                .first()
                .and_then(Value::as_u64)
                .ok_or_else(bridge_error)?;
            page.fetch_limit -= 1;
            page.fetches.push((id, reference.to_owned()));
            Ok(json!(true))
        }
        "title" => Ok(json!(dom.title())),
        "setTitle" => {
            dom.set_title(text(0)?.to_owned())?;
            Ok(Value::Null)
        }
        "html" => Ok(json!(dom.html_element(text(0)?))),
        "byId" => Ok(json!(dom.element_by_id(text(0)?))),
        "select" => Ok(json!(dom.select(node(0)?, text(1)?)?)),
        "newElement" => Ok(json!(dom.create_element(text(0)?)?)),
        "newText" => Ok(json!(dom.create_text(text(0)?.to_owned())?)),
        "text" => Ok(json!(dom.text_content(node(0)?)?)),
        "setText" => {
            dom.set_text(node(0)?, text(1)?.to_owned())?;
            Ok(Value::Null)
        }
        "attribute" => Ok(json!(dom.attribute(node(0)?, text(1)?))),
        "setAttribute" | "removeAttribute" => {
            let value = if op == "setAttribute" {
                Some(text(2)?.to_owned())
            } else {
                None
            };
            dom.set_attribute(node(0)?, text(1)?, value)?;
            Ok(Value::Null)
        }
        "append" => {
            dom.append(node(0)?, node(1)?)?;
            Ok(Value::Null)
        }
        "remove" => {
            dom.remove(node(0)?)?;
            Ok(Value::Null)
        }
        "node" => node_metadata(dom, node(0)?),
        "attachShadow" => {
            let open = match text(1)? {
                "open" => true,
                "closed" => false,
                _ => return Err(bridge_error()),
            };
            Ok(json!(dom.attach_shadow(node(0)?, open)?))
        }
        _ => Err(bridge_error()),
    }
}

fn node_metadata(dom: &Dom, id: NodeId) -> Result<Value> {
    let node = dom.require(id)?;
    let (kind, name) = match &node.kind {
        NodeKind::Document => (9, "#document".into()),
        NodeKind::Fragment => (11, "#document-fragment".into()),
        NodeKind::Doctype { name, .. } => (10, name.clone()),
        NodeKind::Text(_) => (3, "#text".into()),
        NodeKind::Comment(_) => (8, "#comment".into()),
        NodeKind::ProcessingInstruction { target, .. } => (7, target.clone()),
        NodeKind::Element {
            name, namespace, ..
        } => (
            1,
            if namespace == "http://www.w3.org/1999/xhtml" {
                name.to_ascii_uppercase()
            } else {
                name.clone()
            },
        ),
    };
    let shadow = node
        .shadow_root
        .filter(|root| root.open)
        .map(|root| root.id);
    Ok(json!({
        "type": kind, "name": name, "parent": node.parent,
        "children": node.children, "content": node.template_content, "shadow": shadow
    }))
}

fn bridge_error() -> BrowserError {
    BrowserError::invalid_input("invalid DOM bridge arguments")
}
