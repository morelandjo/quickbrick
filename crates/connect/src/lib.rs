//! Connectivity, snapping and collision for bricks on the stud grid.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-ldraw`.

use quickbrick_core::StudPos;
use std::collections::HashSet;

/// Sparse occupancy grid: which stud cells are taken by a part.
#[derive(Debug, Default)]
pub struct Occupancy {
    cells: HashSet<StudPos>,
}

impl Occupancy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_free(&self, pos: StudPos) -> bool {
        !self.cells.contains(&pos)
    }

    /// Mark a cell as occupied. Returns `false` if it already was.
    pub fn occupy(&mut self, pos: StudPos) -> bool {
        self.cells.insert(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupy_blocks_cell() {
        let mut grid = Occupancy::new();
        let p = StudPos::new(1, 2, 0);
        assert!(grid.is_free(p));
        assert!(grid.occupy(p));
        assert!(!grid.is_free(p));
        assert!(!grid.occupy(p));
    }
}
