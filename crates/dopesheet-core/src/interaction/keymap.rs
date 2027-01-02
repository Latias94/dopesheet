//! Exact, platform-independent keyboard chords. Later bindings replace earlier ones.
use super::{Modifiers, TimelineCommand, TimelineKey};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ModifierMask {
    pub shift: bool,
    pub primary: bool,
    pub alt: bool,
}
impl ModifierMask {
    pub const NONE: Self = Self {
        shift: false,
        primary: false,
        alt: false,
    };
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
    pub const PRIMARY: Self = Self {
        primary: true,
        ..Self::NONE
    };
    pub const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };
    pub const PRIMARY_SHIFT: Self = Self {
        shift: true,
        ..Self::PRIMARY
    };
    pub const fn matches(self, mods: Modifiers) -> bool {
        self.shift == mods.shift
            && self.primary == (mods.ctrl || mods.command)
            && self.alt == mods.alt
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KeyBinding {
    pub key: TimelineKey,
    pub modifiers: ModifierMask,
    pub command: TimelineCommand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct KeyMap {
    bindings: Vec<KeyBinding>,
}

use ModifierMask as M;
use TimelineCommand as C;
use TimelineKey as K;

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for KeyMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename = "KeyMap")]
        struct Wire {
            bindings: Vec<KeyBinding>,
        }
        Ok(Self::new(Wire::deserialize(deserializer)?.bindings))
    }
}

impl Default for KeyMap {
    fn default() -> Self {
        let mut map = Self::empty();
        for (key, modifiers, command) in [
            (K::Space, M::NONE, C::TogglePlayback),
            (K::Left, M::NONE, C::StepBackward),
            (K::Right, M::NONE, C::StepForward),
            (K::Left, M::SHIFT, C::StepLargeBackward),
            (K::Right, M::SHIFT, C::StepLargeForward),
            (K::Home, M::NONE, C::SeekStart),
            (K::End, M::NONE, C::SeekEnd),
            (K::Delete, M::NONE, C::DeleteSelection),
            (K::Backspace, M::NONE, C::DeleteSelection),
            (K::Escape, M::NONE, C::Cancel),
            (K::KeyZ, M::PRIMARY, C::Undo),
            (K::KeyZ, M::PRIMARY_SHIFT, C::Redo),
            (K::KeyY, M::PRIMARY, C::Redo),
            (K::KeyF, M::NONE, C::FrameAll),
            (K::KeyF, M::SHIFT, C::FrameSelection),
            (K::KeyA, M::PRIMARY, C::SelectAll),
            (K::KeyC, M::PRIMARY, C::CopySelection),
            (K::KeyV, M::PRIMARY, C::PasteAtPlayhead),
            (K::KeyD, M::PRIMARY, C::DuplicateSelection),
            (K::BracketLeft, M::NONE, C::JumpPrevKey),
            (K::BracketRight, M::NONE, C::JumpNextKey),
            (K::Comma, M::SHIFT, C::JumpPrevMarker),
            (K::Period, M::SHIFT, C::JumpNextMarker),
            (K::KeyL, M::NONE, C::ToggleLoop),
            (K::KeyO, M::NONE, C::ToggleSoftSelection),
            (K::KeyI, M::NONE, C::InsertKeyAtPlayhead),
            (K::KeyM, M::NONE, C::AddMarkerAtPlayhead),
            (K::Plus, M::NONE, C::ZoomIn),
            (K::Plus, M::SHIFT, C::ZoomIn),
            (K::Minus, M::NONE, C::ZoomOut),
            (K::Left, M::ALT, C::NudgeLeft),
            (K::Right, M::ALT, C::NudgeRight),
            (K::KeyK, M::NONE, C::SplitAtPlayhead),
        ] {
            map.bindings.push(KeyBinding {
                key,
                modifiers,
                command,
            });
        }
        map
    }
}
impl KeyMap {
    pub fn new(bindings: impl IntoIterator<Item = KeyBinding>) -> Self {
        let mut map = Self::empty();
        for b in bindings {
            map.bind(b.key, b.modifiers, b.command);
        }
        map
    }
    pub const fn empty() -> Self {
        Self {
            bindings: Vec::new(),
        }
    }
    pub fn bindings(&self) -> &[KeyBinding] {
        &self.bindings
    }
    pub fn bind(&mut self, key: K, modifiers: M, command: C) {
        if let Some(b) = self
            .bindings
            .iter_mut()
            .find(|b| b.key == key && b.modifiers == modifiers)
        {
            b.command = command;
        } else {
            self.bindings.push(KeyBinding {
                key,
                modifiers,
                command,
            });
        }
    }
    pub fn unbind(&mut self, key: K, modifiers: M) -> bool {
        let len = self.bindings.len();
        self.bindings
            .retain(|b| b.key != key || b.modifiers != modifiers);
        len != self.bindings.len()
    }
    pub fn unbind_command(&mut self, command: C) {
        self.bindings.retain(|b| b.command != command);
    }
    pub fn clear(&mut self) {
        self.bindings.clear();
    }
    pub fn resolve(&self, key: K, modifiers: Modifiers) -> Option<C> {
        self.bindings
            .iter()
            .rev()
            .find(|b| b.key == key && b.modifiers.matches(modifiers))
            .map(|b| b.command)
    }
    pub fn blender() -> Self {
        let mut map = Self::default();
        map.bind(K::KeyA, M::NONE, C::SelectAll);
        map.bind(K::KeyA, M::ALT, C::ClearSelection);
        map.bind(K::KeyD, M::SHIFT, C::DuplicateSelection);
        map.bind(K::KeyR, M::NONE, C::ToggleRetimeCage);
        map.bind(K::Home, M::NONE, C::FrameAll);
        map.bind(K::Period, M::NONE, C::FrameSelection);
        map
    }
    pub fn maya() -> Self {
        let mut map = Self::default();
        map.bind(K::KeyF, M::NONE, C::FrameSelection);
        map.bind(K::KeyA, M::NONE, C::FrameAll);
        map.bind(K::Comma, M::NONE, C::JumpPrevKey);
        map.bind(K::Period, M::NONE, C::JumpNextKey);
        map
    }
    pub fn daw() -> Self {
        let mut map = Self::default();
        map.bind(K::KeyS, M::NONE, C::SplitAtPlayhead);
        map.bind(K::Zero, M::NONE, C::SeekStart);
        map.bind(K::Comma, M::NONE, C::NudgeLeft);
        map.bind(K::Period, M::NONE, C::NudgeRight);
        map
    }
}
