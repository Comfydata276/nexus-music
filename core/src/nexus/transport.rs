//! What the app's side of a call to the Nexus server ends in, before anything in it is read.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Stopped,
    Unreachable,
    /// C61: written, and no answer could be read: whether it was done is not known.
    Unconfirmed,
    /// C61 (K6): a written delete whose answer was lost, and core's reads of the server up to
    /// its limit still showed the life it was made under.
    NotYet,
    /// C61 (K6): a written delete whose answer was lost, and core's life for the session has
    /// since moved past it: done. The life now.
    Done { life: u64 },
}

/// An answer as it came.
pub struct TransportReply {
    pub status: u16,
    pub body: Vec<u8>,
}
