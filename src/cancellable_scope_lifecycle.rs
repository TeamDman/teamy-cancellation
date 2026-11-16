use crate::CancellationError;
use crate::CancellationScope;
use crate::CancellationWait;
use crate::cancellation_scope_kind::CancellationScopeKind;
use crate::cancellation_scope_owner::CancellationScopeOwner;
use std::panic::Location;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

/// Admission and cancellation ownership independent of the body's future type.
///
/// Keep these operations out of the typed future's monomorphized poll methods.
/// The caller retains the cancellation wait separately so its registrations
/// outlive user-owned factory/future destructors, as they did before extraction.
#[derive(Debug)]
pub(crate) struct CancellableScopeLifecycle {
    owner: CancellationScopeOwner,
    kind: CancellationScopeKind,
    explanation: Option<String>,
    caller: &'static Location<'static>,
    completed: bool,
    auto_cancel: bool,
}

impl CancellableScopeLifecycle {
    pub(crate) fn new(
        scope: CancellationScope,
        kind: CancellationScopeKind,
        explanation: Option<String>,
        caller: &'static Location<'static>,
    ) -> Self {
        Self {
            owner: CancellationScopeOwner::new(scope),
            kind,
            explanation,
            caller,
            completed: false,
            auto_cancel: true,
        }
    }

    pub(crate) fn cooperative(&mut self) {
        self.auto_cancel = false;
    }

    pub(crate) fn scope(&self) -> &CancellationScope {
        self.owner.scope()
    }

    pub(crate) fn completed(&self) -> bool {
        self.completed
    }

    pub(crate) fn assert_pending(&self) {
        assert!(
            !self.completed,
            "CancellableScopeFuture polled after completion"
        );
    }

    #[inline(never)]
    pub(crate) fn admit(&mut self) -> bool {
        self.owner
            .start(self.kind, self.explanation.take(), self.caller)
    }

    fn stopping(&self) -> bool {
        let scope = self.owner.scope();
        if self.auto_cancel {
            scope.state.stop_if_cancelled(&scope.token)
        } else {
            scope.state.is_closed()
        }
    }

    #[inline(never)]
    pub(crate) fn cancellation_before_poll(
        &mut self,
        cancelled: &mut Option<Pin<Box<CancellationWait>>>,
    ) -> Option<CancellationError> {
        if !self.stopping() {
            return None;
        }
        let error = self.owner.scope().cancellation_error();
        self.finish(cancelled);
        Some(error)
    }

    #[inline(never)]
    pub(crate) fn poll_pending(
        &mut self,
        cancelled: &mut Option<Pin<Box<CancellationWait>>>,
        cx: &mut Context<'_>,
    ) -> Poll<CancellationError> {
        if cancelled
            .as_mut()
            .is_some_and(|cancelled| cancelled.as_mut().poll(cx).is_ready())
        {
            cancelled.take();
        }
        // Registration precedes the final check: cancellation, owner closure,
        // or the last protected descendant finishing cannot lose its wakeup.
        self.owner.scope().state.register_waker(cx.waker());
        self.cancellation_before_poll(cancelled)
            .map_or(Poll::Pending, Poll::Ready)
    }

    #[inline(never)]
    pub(crate) fn finish(&mut self, cancelled: &mut Option<Pin<Box<CancellationWait>>>) {
        self.completed = true;
        cancelled.take();
        self.owner.finish();
        // The typed owner retains its user future/factory until Drop. Their
        // destructors may panic or need a result not yet retained by the caller.
    }

    #[inline(never)]
    pub(crate) fn close_owner(&mut self) {
        self.owner.finish();
    }
}
