//! Text columns with a known list of words.

/// Enums stored as text, for a list that may grow.
///
/// A newer build may have stored a word this one does not know, so `parse`
/// returns `None` for it and the caller decides.
///
/// ```
/// underlay_db::stored_words! {
///     /// Where an order has got to.
///     OrderStatus {
///         Placed => "placed",
///         Sent => "sent",
///     }
/// }
/// assert_eq!(OrderStatus::parse("sent"), Some(OrderStatus::Sent));
/// assert_eq!(OrderStatus::parse("lost"), None);
/// ```
#[macro_export]
macro_rules! stored_words {
    ($($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident => $word:literal,)+ })+) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
            pub enum $name {
                $($(#[$variant_doc])* $variant,)+
            }

            impl $name {
                /// Every known value.
                pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

                /// The stored word.
                pub const fn as_str(self) -> &'static str {
                    match self {
                        $(Self::$variant => $word,)+
                    }
                }

                /// Read a stored word. `None` means this build does not know it.
                pub fn parse(word: &str) -> Option<Self> {
                    match word {
                        $($word => Some(Self::$variant),)+
                        _ => None,
                    }
                }
            }

            impl ::std::fmt::Display for $name {
                fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    f.write_str(self.as_str())
                }
            }
        )+
    };
}
