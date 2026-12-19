//! The one error type: a message for the user.

/// An error to show the user.
#[derive(Debug)]
pub(crate) struct Fail(pub(crate) String);

pub(crate) type Res<T> = Result<T, Fail>;

/// Build a [`Fail`] the way `format!` builds a string.
macro_rules! fail {
    ($($arg:tt)*) => { $crate::error::Fail(format!($($arg)*)) };
}
pub(crate) use fail;
