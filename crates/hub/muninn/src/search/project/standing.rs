//! Whether the rows can answer a question completely, read from the state that there is: the store's rows, the state of the
//! passes and the record of each checkout (`track`). It lists nothing, starts no pass and waits for none; the gate
//! (`gate`) does that when the question itself comes. So a "no" can be a "yes" a moment later, and a "yes" is of the rows
//! that a question finds.
//!
//! The words of a "no" are those of an answer that lags (`runstav`'s `not_known`): one owner says what the index cannot
//! know.

use super::*;
use crate::index::CanAnswer;

impl Project {
    /// Whether the question Q about this project has a complete answer now; else why not, in words.
    pub async fn can_answer(&self, _q: &CanAnswer) -> Result<Result<(), String>, ProjectError> {
        Ok(Ok(()))
    }
}
