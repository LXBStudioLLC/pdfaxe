//! Undo / redo for the open document.
//!
//! Every step stores the whole state it can return to: the document, its
//! serialized bytes (what the renderer shows) and the page list. Documents
//! are shared between steps that didn't change them (reordering and deleting
//! pages only touch the page list), so a long run of page-list edits costs
//! one document copy, not one per step - and stepping back puts the exact
//! earlier bytes on screen without re-serializing anything.

use std::sync::Arc;

use pdfaxe_core::lopdf::Document;

/// One entry of the page list: which page of the document it shows. The
/// list is what gets saved - in this order, without the pages removed from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub src_page: u32,
}

/// The serialized document, shared between the view and the history.
pub type Bytes = Arc<Vec<u8>>;

/// A stored state.
struct Snapshot {
    doc: Arc<Document>,
    bytes: Bytes,
    rows: Vec<Row>,
    /// Revision id of this state. A document is "edited" when its current
    /// revision differs from the revision that was last saved.
    rev: u64,
    /// The action this step undoes (on the undo stack) or redoes (on the
    /// redo stack) - shown in the menu.
    label: String,
    /// Serialized size of the document this step keeps alive on its own;
    /// zero when it shares its document with a neighbouring step.
    weight: usize,
}

/// A state to put back.
pub struct Restore {
    /// The document and its serialized bytes - or `None` when the document
    /// is the same as the current one and only the page list differs, so
    /// nothing needs re-rendering.
    pub doc: Option<(Document, Bytes)>,
    pub rows: Vec<Row>,
    pub rev: u64,
    pub label: String,
}

/// Steps kept at most, and the serialized size of the documents they may
/// hold between them (the in-memory form is a few times larger). The newest
/// step always survives, whatever its size.
const MAX_STEPS: usize = 100;
const MAX_WEIGHT: usize = 256 * 1024 * 1024;

#[derive(Default)]
pub struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// A shared copy of the *current* document, made the first time a step
    /// needs one and reused until the document changes.
    shared: Option<Arc<Document>>,
    next_rev: u64,
}

impl History {
    /// A revision id no state has used yet.
    pub fn fresh_rev(&mut self) -> u64 {
        self.next_rev += 1;
        self.next_rev
    }

    /// The document is about to change (or has): the shared copy no longer
    /// describes it.
    pub fn doc_changed(&mut self) {
        self.shared = None;
    }

    fn snapshot(&mut self, doc: &Document, bytes: &Bytes, rows: &[Row], rev: u64, label: &str) -> Snapshot {
        let (doc, weight) = match &self.shared {
            Some(arc) => (Arc::clone(arc), 0),
            None => {
                let arc = Arc::new(doc.clone());
                self.shared = Some(Arc::clone(&arc));
                (arc, bytes.len())
            }
        };
        Snapshot { doc, bytes: Arc::clone(bytes), rows: rows.to_vec(), rev, label: label.to_owned(), weight }
    }

    /// Turn a stored state into one to put back. `same_doc` means the
    /// current document is already this state's document.
    fn restore(&mut self, target: Snapshot, same_doc: bool) -> Restore {
        let Snapshot { doc, bytes, rows, rev, label, .. } = target;
        let doc = if same_doc {
            None
        } else {
            let doc = match Arc::try_unwrap(doc) {
                Ok(owned) => {
                    self.shared = None;
                    owned
                }
                Err(still_shared) => {
                    // Other steps hold this document too. It is about to be
                    // the current one, so it is also the shared copy.
                    let copy = (*still_shared).clone();
                    self.shared = Some(still_shared);
                    copy
                }
            };
            Some((doc, bytes))
        };
        Restore { doc, rows, rev, label }
    }

    /// Record the current state before `label` changes it. Follow with
    /// [`History::commit`] once the change is made, or [`History::rollback`]
    /// / [`History::forget_last`] if it is not.
    pub fn checkpoint(&mut self, doc: &Document, bytes: &Bytes, rows: &[Row], rev: u64, label: &str) {
        let snap = self.snapshot(doc, bytes, rows, rev, label);
        self.undo.push(snap);
    }

    /// The change after the last checkpoint happened: there is nothing to
    /// redo any more, and old steps may have to make room.
    pub fn commit(&mut self) {
        self.redo.clear();
        while self.undo.len() > 1
            && (self.undo.len() > MAX_STEPS || self.undo.iter().map(|s| s.weight).sum::<usize>() > MAX_WEIGHT)
        {
            self.undo.remove(0);
        }
    }

    /// The change after the last checkpoint failed part-way: hand back the
    /// state from before it. Redo is untouched - a failed operation leaves
    /// no trace.
    pub fn rollback(&mut self) -> Option<Restore> {
        let target = self.undo.pop()?;
        self.shared = None;
        Some(self.restore(target, false))
    }

    /// The change after the last checkpoint turned out to change nothing.
    pub fn forget_last(&mut self) {
        self.undo.pop();
    }

    /// Step back. The arguments are the current state, which becomes
    /// redoable; the result is the state to put back.
    pub fn undo(&mut self, doc: &Document, bytes: &Bytes, rows: &[Row], rev: u64) -> Option<Restore> {
        let label = self.undo.last()?.label.clone();
        let current = self.snapshot(doc, bytes, rows, rev, &label);
        let target = self.undo.pop()?;
        let same_doc = Arc::ptr_eq(&current.doc, &target.doc);
        self.redo.push(current);
        Some(self.restore(target, same_doc))
    }

    /// Step forward again; the mirror image of [`History::undo`].
    pub fn redo(&mut self, doc: &Document, bytes: &Bytes, rows: &[Row], rev: u64) -> Option<Restore> {
        let label = self.redo.last()?.label.clone();
        let current = self.snapshot(doc, bytes, rows, rev, &label);
        let target = self.redo.pop()?;
        let same_doc = Arc::ptr_eq(&current.doc, &target.doc);
        self.undo.push(current);
        Some(self.restore(target, same_doc))
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|s| s.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|s| s.label.as_str())
    }

    #[cfg(test)]
    pub fn depth(&self) -> (usize, usize) {
        (self.undo.len(), self.redo.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: u32) -> Vec<Row> {
        (1..=n).map(|p| Row { src_page: p }).collect()
    }

    fn doc() -> Document {
        Document::with_version("1.7")
    }

    fn bytes(n: usize) -> Bytes {
        Arc::new(vec![0; n])
    }

    #[test]
    fn undo_then_redo_returns_to_the_same_states() {
        let mut h = History::default();
        let (d, b) = (doc(), bytes(10));
        let r0 = h.fresh_rev();
        h.checkpoint(&d, &b, &rows(3), r0, "delete page");
        h.commit();
        let r1 = h.fresh_rev();

        let back = h.undo(&d, &b, &rows(2), r1).expect("one step to undo");
        assert_eq!(back.label, "delete page");
        assert_eq!((back.rows.len(), back.rev), (3, r0));
        assert!(back.doc.is_none(), "a page-list step does not replace the document");
        assert_eq!(h.redo_label(), Some("delete page"));
        assert!(h.undo(&d, &b, &rows(3), r0).is_none(), "nothing further back");

        let forward = h.redo(&d, &b, &rows(3), r0).expect("one step to redo");
        assert_eq!((forward.rows.len(), forward.rev), (2, r1));
        assert_eq!(h.depth(), (1, 0));
    }

    #[test]
    fn a_committed_edit_clears_redo_but_a_failed_one_does_not() {
        let mut h = History::default();
        let (d, b) = (doc(), bytes(10));
        h.checkpoint(&d, &b, &rows(3), 1, "a");
        h.commit();
        h.undo(&d, &b, &rows(2), 2).unwrap();
        assert_eq!(h.depth(), (0, 1));

        h.checkpoint(&d, &b, &rows(3), 1, "fails");
        let back = h.rollback().expect("the checkpoint comes back");
        assert!(back.doc.is_some(), "a rollback always hands the document back");
        assert_eq!(h.depth(), (0, 1), "redo survives a failed operation");

        h.checkpoint(&d, &b, &rows(3), 1, "no-op");
        h.forget_last();
        assert_eq!(h.depth(), (0, 1), "redo survives an operation that changed nothing");

        h.checkpoint(&d, &b, &rows(3), 1, "b");
        h.commit();
        assert_eq!(h.depth(), (1, 0));
    }

    #[test]
    fn page_list_steps_share_one_document_copy() {
        let mut h = History::default();
        let (d, b) = (doc(), bytes(1000));
        h.checkpoint(&d, &b, &rows(3), 1, "move");
        h.commit();
        h.checkpoint(&d, &b, &rows(3), 2, "delete");
        h.commit();
        assert!(Arc::ptr_eq(&h.undo[0].doc, &h.undo[1].doc));
        assert_eq!((h.undo[0].weight, h.undo[1].weight), (1000, 0));
        h.doc_changed();
        h.checkpoint(&d, &b, &rows(3), 3, "watermark");
        h.commit();
        assert!(!Arc::ptr_eq(&h.undo[1].doc, &h.undo[2].doc));
    }

    #[test]
    fn undo_replaces_the_document_only_across_a_document_change() {
        let mut h = History::default();
        let (a, a_bytes) = (doc(), bytes(100));
        // state 0 --move--> state 1 --watermark--> state 2
        h.checkpoint(&a, &a_bytes, &rows(2), 1, "move page");
        h.commit();
        h.checkpoint(&a, &a_bytes, &rows(2), 2, "watermark");
        h.doc_changed();
        h.commit();
        let (b, b_bytes) = (Document::with_version("2.0"), bytes(200));

        let to_1 = h.undo(&b, &b_bytes, &rows(2), 3).unwrap();
        assert_eq!(to_1.label, "watermark");
        let (doc_1, bytes_1) = to_1.doc.expect("the watermark changed the document");
        assert_eq!(doc_1.version, "1.7");
        assert!(Arc::ptr_eq(&bytes_1, &a_bytes), "the earlier bytes come back as they were");
        let to_0 = h.undo(&a, &a_bytes, &rows(2), 2).unwrap();
        assert!(to_0.doc.is_none(), "moving a page only touched the page list");

        let fwd_1 = h.redo(&a, &a_bytes, &rows(2), 1).unwrap();
        assert!(fwd_1.doc.is_none());
        let fwd_2 = h.redo(&a, &a_bytes, &rows(2), 2).unwrap();
        assert_eq!(fwd_2.rev, 3);
        let (doc_2, bytes_2) = fwd_2.doc.expect("redoing the watermark replaces the document");
        assert_eq!(doc_2.version, "2.0");
        assert!(Arc::ptr_eq(&bytes_2, &b_bytes));
    }

    #[test]
    fn history_is_bounded_but_never_empty_after_a_commit() {
        let mut h = History::default();
        let d = doc();
        let small = bytes(1);
        for i in 0..(MAX_STEPS as u64 + 20) {
            h.doc_changed();
            h.checkpoint(&d, &small, &rows(1), i, "edit");
            h.commit();
        }
        assert_eq!(h.depth().0, MAX_STEPS);

        // Weight is counted, not allocated: pretend the last step is huge.
        h.doc_changed();
        h.checkpoint(&d, &small, &rows(1), 999, "huge");
        h.undo.last_mut().unwrap().weight = MAX_WEIGHT * 2;
        h.commit();
        assert_eq!(h.depth().0, 1, "an oversized step evicts the rest but stays");
    }
}
