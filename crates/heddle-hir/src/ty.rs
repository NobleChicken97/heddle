//! The Heddle type system surface.

use crate::{EnumId, SpriteId, StructId};

/// What a function does to the world, inferred from its body and its callees.
///
/// The optimizer uses this to decide what may be duplicated, moved or reordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    /// Can give the scheduler control back: `wait`, `broadcast and wait`, or a loop in a
    /// non-warp function.
    pub yields: bool,
    /// Changes observable state: variables, lists, sprite properties, sound.
    pub mutates: bool,
    /// Reads something that can change between yields: mouse, timer, `x()`/`y()`, random.
    pub volatile: bool,
    /// Starts concurrent work: clones, broadcasts.
    pub spawns: bool,
}

impl Effects {
    /// The empty effect set.
    pub const PURE: Self = Self {
        yields: false,
        mutates: false,
        volatile: false,
        spawns: false,
    };

    /// Whether the function has no observable effect.
    #[must_use]
    pub fn is_pure(self) -> bool {
        self == Self::PURE
    }

    /// Adds every effect in `other`.
    pub fn merge(&mut self, other: Self) {
        self.yields |= other.yields;
        self.mutates |= other.mutates;
        self.volatile |= other.volatile;
        self.spawns |= other.spawns;
    }

    /// A compact, stable label such as `yield mutate`.
    #[must_use]
    pub fn label(self) -> String {
        if self.is_pure() {
            return "pure".to_owned();
        }
        let mut parts = Vec::new();
        if self.yields {
            parts.push("yield");
        }
        if self.volatile {
            parts.push("volatile");
        }
        if self.mutates {
            parts.push("mutate");
        }
        if self.spawns {
            parts.push("spawn");
        }
        parts.join(" ")
    }
}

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
