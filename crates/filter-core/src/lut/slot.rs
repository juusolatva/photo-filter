//! The LUT slot of the edit model.
use super::{CubeLut, LUT_MAX_SIZE, LUT_MIN_SIZE, node_count};
use crate::edit::{ModelError, Validate};
use std::sync::Arc;

/// The LUT of the Finishing section. A non-nullable enum so that a preset
/// patch can express "clear the LUT" (`Option<Arc<_>>` would serialize `None`
/// as `null`, which reads back as "field absent").
#[derive(Clone, Debug, Default)]
pub enum LutSlot {
    #[default]
    None,
    Cube(Arc<CubeLut>),
}
impl PartialEq for LutSlot {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, Self::None) => true,
            (Self::Cube(a), Self::Cube(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }
}
impl LutSlot {
    pub fn cube(&self) -> Option<&Arc<CubeLut>> {
        match self {
            Self::None => None,
            Self::Cube(lut) => Some(lut),
        }
    }
    /// Reuse `current`'s `Arc` when this is the same LUT (lattice and title), so
    /// an identical load or preset creates no undo step and no GPU upload.
    pub fn interned(self, current: &Self) -> Self {
        match (&self, current) {
            (Self::Cube(a), Self::Cube(b)) if a.same_lattice(b) && a.title == b.title => {
                current.clone()
            }
            _ => self,
        }
    }
    /// Conservative heap estimate; shared `Arc`s are deliberately not deduplicated.
    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Cube(lut) => {
                std::mem::size_of::<CubeLut>() + lut.texels.len() * 2 + lut.title.len()
            }
        }
    }
    /// Constant-time: the other invariants hold by construction.
    fn check(&self) -> Result<(), ModelError> {
        let Self::Cube(lut) = self else { return Ok(()) };
        let size = lut.size();
        if !(LUT_MIN_SIZE..=LUT_MAX_SIZE).contains(&size)
            || lut.texels.len() != 3 * node_count(size)
        {
            return Err(ModelError("invalid LUT".into()));
        }
        Ok(())
    }
}
impl Validate for LutSlot {
    fn validate(&self) -> Result<(), ModelError> {
        self.check()
    }
}
