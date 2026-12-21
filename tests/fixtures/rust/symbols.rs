//! Crate docs are not a symbol.
use std::fmt;

/// A store of rows.
///
/// Second paragraph.
#[derive(Debug, Clone)]
pub struct Store<T> {
    pub rows: Vec<T>,
    limit: usize,
}

pub(crate) struct Unit;
struct Pair(Kind, u32);

union Bits {
    a: u32,
    b: f32,
}

/** Block doc. */
pub enum Kind {
    Plain,
    Boxed(Box<Kind>),
}

pub type Rows = Vec<Kind>;
pub const LIMIT: usize = 10;
static mut COUNT: u32 = 0;

pub trait Loader: Send {
    const NAME: &'static str;
    type Out;
    fn load(&self, path: &str) -> Self::Out;
    /// Has a body.
    fn twice(&self) {
        self.load("a");
    }
}

impl<T> Store<T> {
    pub const EMPTY: usize = 0;

    /// Makes one.
    pub fn new(limit: usize) -> Self {
        fn inner() {}
        inner();
        Store { rows: Vec::new(), limit }
    }

    fn len(&self) -> usize {
        self.rows.len()
    }
}

impl Store<u8> {
    fn only_u8(&self) {}
}

impl<T> fmt::Display for Store<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.len())
    }
}

impl<T> fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Loader for super::other::Far {
    const NAME: &'static str = "far";
    type Out = Kind;
    fn load(&self, _: &str) -> Kind {
        Kind::Plain
    }
}

impl Marker for Unit {}

#[macro_export]
macro_rules! shout {
    ($x:expr) => {
        println!("{}", $x)
    };
}

extern "C" {
    fn from_c(x: u32) -> u32;
}

pub mod nested {
    pub struct Deep;
    impl Deep {
        pub fn go(&self) {}
    }
    pub mod more {
        pub fn leaf() {}
    }
}

pub fn r#type() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works() {
        assert_eq!(Store::<u8>::new(1).len(), 0);
    }
}
