use std::fmt;

#[derive(Debug)]
pub enum Error {
    // the operating system refused to read or write
    Io(std::io::Error),
    // bytes on disk do not match their checksum or layout: never silently ignored
    Corrupt(String),
    // another process holds the database directory
    Locked,
    // a key or value is larger than the on-disk format allows
    TooLarge,
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "i/o error: {e}"),
            Error::Corrupt(what) => write!(f, "corrupt data: {what}"),
            Error::Locked => f.write_str("database is open in another process"),
            Error::TooLarge => f.write_str("key or value too large"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
