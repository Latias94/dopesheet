//! Headless sub-sequence drill-in breadcrumb bar model (`no_std + alloc`).

use alloc::vec::Vec;

use crate::interaction::{BreadcrumbItem, SubSequenceNavStack};

/// Declarative breadcrumb bar state projected from a sub-sequence navigation stack.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BreadcrumbBarModel {
    pub items: Vec<BreadcrumbItem>,
}

impl BreadcrumbBarModel {
    pub fn from_items(items: Vec<BreadcrumbItem>) -> Self {
        Self { items }
    }

    pub fn from_nav_stack(nav: &SubSequenceNavStack) -> Self {
        Self {
            items: nav.breadcrumbs(),
        }
    }

    /// Returns `true` when drilled into at least one nested sub-sequence (`depth > 0`).
    #[inline]
    pub fn is_nested(&self) -> bool {
        self.items.len() > 1
    }

    /// Returns `true` when popping up at least one level is possible.
    #[inline]
    pub fn can_pop(&self) -> bool {
        self.items.len() > 1
    }

    /// Active (deepest) breadcrumb item, if any.
    #[inline]
    pub fn current(&self) -> Option<&BreadcrumbItem> {
        self.items.last()
    }

    /// Resolves a click on breadcrumb `index` into the target depth to pop to.
    /// Returns `None` if `index` is out of range or already points to the deepest active level.
    #[inline]
    pub fn target_depth_for_click(&self, index: usize) -> Option<usize> {
        if index >= self.items.len() || index + 1 == self.items.len() {
            return None;
        }
        Some(self.items[index].depth)
    }
}
