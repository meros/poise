//! The seat: who has a device of the user, and what is held on it.
//!
//! It keeps facts and decides nothing: the host says which surface gets what a device does. A device's
//! file names none of the protocols that hang on to it, such as the shapes of the cursor. They ask it.

pub(crate) mod pen;
