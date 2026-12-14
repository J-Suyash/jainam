//! Retained amount-only commercial customer-note draft. Note browsing,
//! issuance, spending, refunds and reversal are outside UI-1, not dead controls.

use gpui::{Context, Entity, Render, Window, div, prelude::*};
use uuid::Uuid;

use super::return_entry::{DraftKind, LookupReader, ReturnEntryView, SharedDraftStore};

pub(crate) struct CreditNotesView {
    draft: Entity<ReturnEntryView>,
}

impl CreditNotesView {
    pub(crate) fn new(
        drafts: Option<SharedDraftStore>,
        drafts_status: String,
        reader: LookupReader,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            draft: cx.new(|cx| {
                ReturnEntryView::new(DraftKind::CustomerCredit, drafts, drafts_status, reader, cx)
            }),
        }
    }

    pub(crate) fn install(&mut self, cx: &mut Context<Self>) {
        self.draft.update(cx, |view, cx| view.install(cx));
    }

    pub(crate) fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft
            .update(cx, |view, cx| view.focus_initial(window, cx));
    }

    pub(crate) fn refresh_on_activate(&mut self, cx: &mut Context<Self>) {
        self.draft
            .update(cx, |view, cx| view.refresh_on_activate(cx));
    }

    pub(crate) fn prepare_from_history(
        &mut self,
        document_id: Uuid,
        completed_revision: i64,
        cx: &mut Context<Self>,
    ) {
        self.draft.update(cx, |view, cx| {
            view.prepare_credit_customer_from_history(document_id, completed_revision, cx)
        });
    }
}

impl Render for CreditNotesView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.draft.clone())
    }
}
