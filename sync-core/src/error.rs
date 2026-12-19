use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("network error: {0}")]
    Network(String),
    #[error("the server answered {status} for {what}")]
    Http { status: u16, what: String },
    #[error("the encryption password does not match the remote")]
    WrongPassword,
    #[error("could not decrypt: {0}")]
    Decrypt(String),
    #[error("bad data from the remote: {0}")]
    BadRemoteData(String),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("the remote is empty but {0} notes were synced with it before; check the sync settings (nothing was deleted)")]
    RemoteLooksEmpty(usize),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, SyncError>;
