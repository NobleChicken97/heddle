//! The Heddle type system surface.

use crate::{EnumId, SpriteId, StructId};

/// A type as Heddle source sees it.
///
/// Lowering (scalarised, struct-of-arrays, boxed) is decided later by the layout planner;
/// at this stage a type only needs identity and enough structure to check programs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum Ty {
    /// An error was already reported; suppress follow-on diagnostics.
    #[default]
    Error,
    /// Inference has not reached this value yet.
    Unknown,
    /// No value: the result of a function that returns nothing.
    Unit,
    /// A Scratch boolean reporter.
    Bool,
    /// An integer, lowered to `f64` with debug-only checks.
    I64,
    /// A floating-point number, lowered to a Scratch number.
    F64,
    /// A Scratch string.
    Str,
    /// A Scratch list.
    List(Box<Ty>),
    /// A struct declared in this project.
    Struct(StructId),
    /// An enum declared in this project.
    Enum(EnumId),
    /// A sprite or the stage.
    Sprite(SpriteId),
}

impl Ty {
    /// Whether the type is a number that can feed arithmetic.
    #[must_use]
    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::I64 | Self::F64)
    }

    /// Whether the type can be assigned without an explicit conversion.
    ///
    /// `i64` widens to `f64`; nothing else converts implicitly.
    #[must_use]
    pub fn accepts(&self, from: &Self) -> bool {
        if self == from
            || matches!(self, Self::Error)
            || matches!(from, Self::Error | Self::Unknown)
        {
            return true;
        }
        matches!((self, from), (Self::F64, Self::I64))
    }
}
