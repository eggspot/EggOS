//! Sets of named bits.

/// A set of bits, each with a name.
macro_rules! bits {
    (
        $(#[$note:meta])*
        $name:ident: $kind:ty {
            $($(#[$bit_note:meta])* $bit:ident = $place:expr;)*
        }
    ) => {
        $(#[$note])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
        pub struct $name(pub $kind);

        impl $name {
            pub const NONE: Self = Self(0);
            $($(#[$bit_note])* pub const $bit: Self = Self(1 << $place);)*

            /// Whether all of `other` are in it.
            pub const fn has(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }

            /// Whether any of `other` is in it.
            pub const fn has_any(self, other: Self) -> bool {
                self.0 & other.0 != 0
            }

            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }

            /// Both together.
            pub const fn and(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }

            /// Those not in `other`.
            pub const fn without(self, other: Self) -> Self {
                Self(self.0 & !other.0)
            }
        }

        impl core::ops::BitOr for $name {
            type Output = Self;

            fn bitor(self, other: Self) -> Self {
                self.and(other)
            }
        }

        impl core::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, other: Self) {
                *self = self.and(other);
            }
        }
    };
}

pub(crate) use bits;
