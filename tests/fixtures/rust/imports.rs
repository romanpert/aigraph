use std::collections::HashMap;
use crate::model::{self, Lang, SymbolKind as Kind, deep::{Far, Near as N}};
use self::local::thing;
use super::{up, super::top};
pub use crate::git::Repo;
pub(crate) use field_ids;
use crate::prelude::*;
use {crate::a::b, crate::c};
use serde;
use serde_json as json;
use crate::traits::Ext as _;
use ::rooted::Item;
use r#type::r#fn;
extern crate alloc;
extern crate core as base;

mod plain;
pub mod shown;
#[path = "../odd/place.rs"]
mod odd;

mod inline {
    use super::up_one;
    use super::super::up_two;
    use self::own::X;
    use super::*;
    use crate::other::*;
    mod below;
    mod again {
        use super::sibling;
        mod lowest;
    }
}

fn body() {
    use crate::late::Late;
    Late::new();
}
