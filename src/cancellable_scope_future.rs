use crate::CancellationError;
use crate::CancellationScope;
use crate::CancellationWait;
use crate::cancellable_scope_lifecycle::CancellableScopeLifecycle;
use crate::cancellation_scope_kind::CancellationScopeKind;
use std::fmt;
use std::panic::Location;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

/// Owns one lazily admitted future and its linked cancellation execution scope.
///
/// Protected descendants keep owning wrappers polling across suspension. The
/// caller must still retain this future: explicit drop, ordinary errors, task
/// aborts, and fail-fast combinators are not postponed. Parallel required work
/// needs a coordinator that deliberately drains it on those paths.
///
/// The inner future stays owned until this wrapper is dropped, even after a
/// result is returned. This preserves outcome/destructor ordering and borrowed
/// sources must remain valid until the wrapper is dropped.
#[must_use = "Futures do nothing unless polled or awaited"]
pub struct CancellableScopeFuture<C, F: IntoFuture> {
    lifecycle: CancellableScopeLifecycle,
    factory: Option<Box<C>>,
    future: Option<Pin<Box<F::IntoFuture>>>,
    cancelled: Option<Pin<Box<CancellationWait>>>,
}

impl<C, F: IntoFuture> CancellableScopeFuture<C, F> {
    pub(crate) fn new(
        scope: CancellationScope,
        kind: CancellationScopeKind,
        explanation: Option<String>,
        factory: C,
        caller: &'static Location<'static>,
    ) -> Self {
        Self {
            cancelled: Some(Box::pin(scope.cancelled())),
            lifecycle: CancellableScopeLifecycle::new(scope, kind, explanation, caller),
            factory: Some(Box::new(factory)),
            future: None,
        }
    }

    pub(crate) fn cooperative(mut self) -> Self {
        self.lifecycle.cooperative();
        self
    }
}

impl<C, F, T, E> Future for CancellableScopeFuture<C, F>
where
    C: FnOnce(CancellationScope) -> F,
    F: IntoFuture<Output = Result<T, E>>,
    E: From<CancellationError>,
{
    type Output = Result<T, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        this.lifecycle.assert_pending();

        if let Some(factory) = this.factory.take() {
            if !this.lifecycle.admit() {
                let error = this.lifecycle.scope().cancellation_error();
                // Do not destroy captured caller data in the rejected factory
                // until the wrapper is dropped, for the same ordering as futures.
                this.factory = Some(factory);
                this.lifecycle.finish(&mut this.cancelled);
                return Poll::Ready(Err(error.into()));
            }
            this.future = Some(Box::pin(
                factory(this.lifecycle.scope().clone()).into_future(),
            ));
        }

        if let Some(error) = this.lifecycle.cancellation_before_poll(&mut this.cancelled) {
            return Poll::Ready(Err(error.into()));
        }

        let result = this
            .future
            .as_mut()
            .expect("An admitted scope has a future")
            .as_mut()
            .poll(cx);
        if let Poll::Ready(result) = result {
            this.lifecycle.finish(&mut this.cancelled);
            return Poll::Ready(result);
        }

        this.lifecycle
            .poll_pending(&mut this.cancelled, cx)
            .map(|error| Err(error.into()))
    }
}

impl<C, F: IntoFuture> Drop for CancellableScopeFuture<C, F> {
    fn drop(&mut self) {
        // Invalidate saved handles before user-owned fields are destroyed.
        self.lifecycle.close_owner();
    }
}

impl<C, F: IntoFuture> fmt::Debug for CancellableScopeFuture<C, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancellableScopeFuture")
            .field("scope", self.lifecycle.scope())
            .field("completed", &self.lifecycle.completed())
            .finish_non_exhaustive()
    }
}
