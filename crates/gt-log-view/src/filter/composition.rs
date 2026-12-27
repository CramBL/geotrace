use std::borrow::Cow;

use strum::{Display, EnumIter};

use super::matches::EntryMatches;

#[derive(Clone, Copy, Debug, Default, Display, EnumIter, Eq, PartialEq)]
pub enum FilterGroupOperator {
    #[default]
    All,
    Any,
}

impl FilterGroupOperator {
    /// Returns `None` when the group has no participating conditions.
    pub fn compose<'a>(self, conditions: &[&'a EntryMatches]) -> Option<Cow<'a, EntryMatches>> {
        match conditions {
            [] => None,
            [only] => Some(Cow::Borrowed(*only)),
            many => Some(Cow::Owned(match self {
                Self::All => EntryMatches::intersection(many),
                Self::Any => EntryMatches::union(many),
            })),
        }
    }
}
