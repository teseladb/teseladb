//! The client side of the protocol (036 T015), without I/O: what a session needs to be the client of another server. A
//! [`login::Login`] goes from the first byte to a [`conversation::Conversation`], which sends the orders and gives the
//! answers. Whoever has the network moves the bytes.

pub mod channel;
pub mod conninfo;
pub mod conversation;
pub mod login;
pub mod options;
mod scram;
pub mod statement;

pub use channel::{Files, tls_config};
pub use conversation::{Conversation, Taken, error_text};
pub use login::{Again, Failure, Login, RANDOM, Start, Step, encrypts_first};
pub use options::{Keepalive, Options, Place, SslMode, Wanted};
