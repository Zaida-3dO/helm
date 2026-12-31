//! The op registry: the seam through which every crate adds `api` operations.

use crate::events::EventSink;
use crate::services::Services;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// How an op runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpClass {
    /// On the async runtime (send, stop, answer and similar).
    Async,
    /// On the blocking pool.
    Blocking,
    /// On the blocking pool, holding the global `maintenance` lock (not reentrant).
    Maintenance,
    /// On the blocking pool, holding one of the two `inspections` permits (expensive reads).
    Heavy,
}

/// An op failure as the renderer sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
    /// The one generic refusal for unknown ops and unauthorised callers. It names no op.
    pub fn refused() -> Self {
        Self::new("refused", "This operation is not available here.")
    }
    pub fn bad_args(message: impl Into<String>) -> Self {
        Self::new("bad_args", message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new("conflict", message)
    }
}

/// What a handler receives besides its arguments.
#[derive(Clone)]
pub struct OpCtx {
    pub services: Arc<Services>,
    pub events: Arc<dyn EventSink>,
}

pub type OpResult = Result<Value, ApiError>;
pub type BoxFuture = Pin<Box<dyn Future<Output = OpResult> + Send>>;

/// A check the dispatcher makes before an op's own handler: it may answer the call itself (the
/// future it returns is the op's result) or return `None` to let the handler run. A crate that
/// serves some calls from elsewhere (chats that run on another device) installs one as the
/// [`OpIntercept`] service. It must be quick and never block: it runs on the async runtime.
pub trait OpInterceptor: Send + Sync {
    fn intercept(&self, ctx: &OpCtx, op: &str, args: &Value) -> Option<BoxFuture>;
}

/// The service that holds the app's interceptor.
pub struct OpIntercept(pub Arc<dyn OpInterceptor>);

/// What the dispatcher does to every op's arguments before anything reads them, the interceptor
/// included: a crate that must keep something out of every handler installs one as the
/// [`ScrubArgs`] service. It must be quick when there is nothing to take out.
pub trait ArgScrubber: Send + Sync {
    fn scrub(&self, ctx: &OpCtx, op: &str, args: &mut Value);
}

/// The service that holds the app's scrubber.
pub struct ScrubArgs(pub Arc<dyn ArgScrubber>);
pub(crate) type BlockingFn = Arc<dyn Fn(&OpCtx, Value) -> OpResult + Send + Sync>;
pub(crate) type AsyncFn = Arc<dyn Fn(OpCtx, Value) -> BoxFuture + Send + Sync>;

#[derive(Clone)]
pub(crate) enum Handler {
    Blocking(BlockingFn),
    Async(AsyncFn),
}

#[derive(Clone)]
pub(crate) struct Op {
    pub class: OpClass,
    pub handler: Handler,
}

/// Every op the host serves. Names are unique; registering a name twice panics at startup, so a
/// clash between crates is caught by the first test that builds the registry.
#[derive(Default, Clone)]
pub struct OpRegistry {
    pub(crate) ops: BTreeMap<String, Op>,
    /// Ops only a window may call: the host cannot run them for a tool.
    pub(crate) window_only: std::collections::BTreeSet<String>,
}

impl OpRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a blocking op in `class` (`Blocking`, `Maintenance` or `Heavy`).
    pub fn blocking(
        &mut self,
        name: &str,
        class: OpClass,
        f: impl Fn(&OpCtx, Value) -> OpResult + Send + Sync + 'static,
    ) -> &mut Self {
        assert_ne!(
            class,
            OpClass::Async,
            "use OpRegistry::async_op for async ops"
        );
        self.add(
            name,
            Op {
                class,
                handler: Handler::Blocking(Arc::new(f)),
            },
        )
    }

    /// Keep `name` to the app's windows: [`crate::Dispatcher::call_host`] refuses it, so no
    /// tool can do it for a chat.
    pub fn window_only(&mut self, name: &str) -> &mut Self {
        self.window_only.insert(name.to_owned());
        self
    }

    /// Add an op that runs on the async runtime.
    pub fn async_op<F, Fut>(&mut self, name: &str, f: F) -> &mut Self
    where
        F: Fn(OpCtx, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OpResult> + Send + 'static,
    {
        let f: AsyncFn = Arc::new(move |ctx, args| Box::pin(f(ctx, args)));
        self.add(
            name,
            Op {
                class: OpClass::Async,
                handler: Handler::Async(f),
            },
        )
    }

    fn add(&mut self, name: &str, op: Op) -> &mut Self {
        if self.ops.insert(name.to_owned(), op).is_some() {
            panic!("api op registered twice: {name}");
        }
        self
    }

    pub fn contains(&self, name: &str) -> bool {
        self.ops.contains_key(name)
    }

    pub fn class_of(&self, name: &str) -> Option<OpClass> {
        self.ops.get(name).map(|o| o.class)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.ops.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "registered twice")]
    fn duplicate_names_panic() {
        let mut r = OpRegistry::new();
        r.blocking("x", OpClass::Blocking, |_, _| Ok(Value::Null));
        r.blocking("x", OpClass::Heavy, |_, _| Ok(Value::Null));
    }

    #[test]
    fn classes_are_recorded() {
        let mut r = OpRegistry::new();
        r.blocking("m", OpClass::Maintenance, |_, _| Ok(Value::Null));
        r.async_op("a", |_, _| async { Ok(Value::Null) });
        assert_eq!(r.class_of("m"), Some(OpClass::Maintenance));
        assert_eq!(r.class_of("a"), Some(OpClass::Async));
        assert_eq!(r.names().collect::<Vec<_>>(), ["a", "m"]);
    }
}
