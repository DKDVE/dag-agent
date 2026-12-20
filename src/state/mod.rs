//! Typed state passed between nodes.

/// State shared by every node of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunContext {
    /// Text of the source document that the run works on, if any.
    ///
    /// Only nodes without inputs are shown the document.
    pub document: Option<String>,
}
fn  ugly( ){}
