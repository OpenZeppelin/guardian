//! Code of the note scripts a proposal carries.
//!
//! The node serves a public note with only the root of its script. Guardian executes a proposal
//! from its stored request alone and holds no code registry, so it can run a script only when
//! the note carries its code or the script is built in.

use std::sync::LazyLock;

use miden_protocol::note::{Note, NoteScript};
use miden_tx::{MastForestStore, TransactionMastStore};

use crate::error::{MultisigError, Result};

static BUILT_IN_CODE: LazyLock<TransactionMastStore> = LazyLock::new(TransactionMastStore::new);

pub(crate) struct NoteScriptCode;

impl NoteScriptCode {
    /// Refuses a note whose script an executor without a code registry could not run.
    pub(crate) fn ensure_carried(notes: &[Note]) -> Result<()> {
        match notes.iter().find(|note| Self::is_missing(note.script())) {
            Some(note) => Err(MultisigError::ConsumeNoteScriptCodeMissing {
                note_id: note.id(),
                script_root: note.script().root().as_word(),
            }),
            None => Ok(()),
        }
    }

    fn is_missing(script: &NoteScript) -> bool {
        let holds_only_its_root = script.mast().local_procedure_digests().next().is_none();
        holds_only_its_root && BUILT_IN_CODE.get(&script.root().as_word()).is_none()
    }
}

#[cfg(test)]
mod tests {
    use miden_client::assembly::CodeBuilder;
    use miden_protocol::Word;
    use miden_protocol::account::AccountId;
    use miden_protocol::note::{
        NoteAssets, NoteAttachments, NoteRecipient, NoteStorage, NoteType, PartialNoteMetadata,
    };
    use miden_standards::note::P2idNote;

    use super::*;

    fn custom_script() -> NoteScript {
        CodeBuilder::new()
            .compile_note_script("@note_script\npub proc main\n    push.7 drop\nend")
            .unwrap()
    }

    fn note_with(script: NoteScript) -> Note {
        let sender = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
        Note::with_attachments(
            NoteAssets::new(Vec::new()).unwrap(),
            PartialNoteMetadata::new(sender, NoteType::Public),
            NoteRecipient::new(Word::from([3u32; 4]), script, NoteStorage::default()),
            NoteAttachments::default(),
        )
    }

    #[test]
    fn a_root_only_custom_script_is_refused_as_not_carried() {
        let script = custom_script();
        let root_only = note_with(NoteScript::from_root(script.root()));

        let error = NoteScriptCode::ensure_carried(std::slice::from_ref(&root_only)).unwrap_err();

        assert_eq!(error.code(), Some("consume_notes_note_script_code_missing"));
        assert!(matches!(
            error,
            MultisigError::ConsumeNoteScriptCodeMissing { note_id, script_root }
                if note_id == root_only.id() && script_root == script.root().as_word()
        ));
    }

    #[test]
    fn built_in_and_full_scripts_count_as_carried() {
        let built_in = note_with(NoteScript::from_root(P2idNote::script().root()));

        NoteScriptCode::ensure_carried(&[built_in, note_with(custom_script())]).unwrap();
    }

    #[test]
    fn a_full_script_stays_carried_through_the_proposal_wire_format() {
        let carried = crate::proposal::SerializedNote::from_note(&note_with(custom_script()))
            .to_note()
            .unwrap();

        NoteScriptCode::ensure_carried(&[carried]).unwrap();
    }
}
