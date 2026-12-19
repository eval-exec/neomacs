pub(crate) use super::window_state::{
    Cells, PointCellRole, PointOrder, PointRowData, PointRowIterMode,
};
pub use super::window_state::{
    DisplayPointRow, DisplayPointRowIter, DisplayPointRows, DisplayPointRowsMode, PointCell,
};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::{Arc, OnceLock};

use neovm_edit::buffer::LispCharPos1;

use super::window_state::DisplayPointSnapshot;
use neomacs_display_protocol::posn_object_extent::PosnPointRole as DisplayPointRole;

impl DisplayPointRowsMode {
    #[inline]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

pub fn display_point_rows_mode() -> DisplayPointRowsMode {
    static MODE: OnceLock<DisplayPointRowsMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("NEOMACS_PRESENT_POINT_ROWS")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("on" | "1" | "true" | "yes") => DisplayPointRowsMode::On,
            Some("verify") => DisplayPointRowsMode::Verify,
            _ => DisplayPointRowsMode::Off,
        }
    })
}

impl PointRowIterMode {
    #[inline]
    #[doc(hidden)]
    pub fn from_setting(setting: Option<&str>) -> Self {
        match setting
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("on" | "1" | "true" | "yes") => Self::On,
            _ => Self::Off,
        }
    }
}

#[inline]
fn point_row_iter_mode() -> PointRowIterMode {
    static MODE: OnceLock<PointRowIterMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        PointRowIterMode::from_setting(std::env::var("NEOMACS_POINT_ROW_ITER").ok().as_deref())
    })
}

const _: [(); 16] = [(); std::mem::size_of::<PointCell>()];

impl PointCell {
    #[doc(hidden)]
    pub fn encode(point: &DisplayPointSnapshot, base: i64, y: i64) -> Option<Self> {
        Some(Self {
            position_delta: point
                .buffer_pos
                .as_i64()
                .checked_sub(base)?
                .try_into()
                .ok()?,
            x: point.x.try_into().ok()?,
            col: point.col.try_into().ok()?,
            width: point.width.try_into().ok()?,
            height: point.height.try_into().ok()?,
            y_offset: point.y.checked_sub(y)?.try_into().ok()?,
            role: match point.role {
                DisplayPointRole::Glyph => PointCellRole::Glyph,
                DisplayPointRole::OverlaidMarker => PointCellRole::OverlaidMarker,
                DisplayPointRole::InsertionBoundary => PointCellRole::InsertionBoundary,
                DisplayPointRole::SyntheticBoundary => PointCellRole::SyntheticBoundary,
                DisplayPointRole::OverlayString => PointCellRole::OverlayString,
                DisplayPointRole::QueryAnchor => PointCellRole::QueryAnchor,
            },
        })
    }
}

impl PointOrder {
    #[doc(hidden)]
    pub fn for_points<K: Ord>(
        points: &[DisplayPointSnapshot],
        mut key: impl FnMut(&DisplayPointSnapshot) -> K,
    ) -> Self {
        if points.is_sorted_by_key(&mut key) {
            return Self::Identity { len: points.len() };
        }
        let mut indices: Vec<_> = (0..points.len()).collect();
        // Stable ties retain the producer's original walk order.
        indices.sort_by_key(|&index| key(&points[index]));
        Self::new(indices)
    }

    #[doc(hidden)]
    pub fn new(indices: Vec<usize>) -> Self {
        if let Some(compact) = indices
            .iter()
            .map(|&index| u32::try_from(index).ok())
            .collect::<Option<Vec<_>>>()
        {
            Self::Compact(compact.into())
        } else {
            Self::Wide(indices.into())
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        match self {
            Self::Identity { len } => *len,
            Self::Compact(indices) => indices.len(),
            Self::Wide(indices) => indices.len(),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn get(&self, index: usize) -> usize {
        match self {
            // All private consumers bound their index by len(); point() also
            // checks the authoritative cell array when the index is decoded.
            Self::Identity { .. } => index,
            Self::Compact(indices) => indices[index] as usize,
            Self::Wide(indices) => indices[index],
        }
    }
}

#[inline]
fn shifted(value: i64, original_base: i64, new_base: i64) -> Option<i64> {
    i64::try_from(i128::from(value) - i128::from(original_base) + i128::from(new_base)).ok()
}

impl DisplayPointRow {
    /// Freeze one row. Points may be in visual or source order, including bidi.
    /// Empty rows contain no point cells and use an inert zero placement.
    pub fn from_points(mut points: Vec<DisplayPointSnapshot>) -> Self {
        Self::from_points_reusing(&mut points)
    }

    /// Freeze one producer-owned row and leave its scratch vector empty.
    /// Compact cells retain the vector's allocation for the next row; wide
    /// geometry transfers its original points into immutable shared storage.
    /// The caller exclusively owns scratch. Concurrent readers share only the
    /// initialized immutable arrays, never a producer's mutable allocation.
    pub fn from_points_reusing(points: &mut Vec<DisplayPointSnapshot>) -> Self {
        let row = points.first().map_or(0, |point| point.row);
        let y = points.first().map_or(0, |point| point.y);
        let base = points
            .iter()
            .map(|point| point.buffer_pos.as_i64())
            .min()
            .unwrap_or(0);
        Self::freeze_placement(row, y, base, points)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn from_placement(
        row: i64,
        y: i64,
        buffer_base: i64,
        mut points: Vec<DisplayPointSnapshot>,
    ) -> Self {
        Self::freeze_placement(row, y, buffer_base, &mut points)
    }

    #[doc(hidden)]
    pub fn freeze_placement(
        row: i64,
        y: i64,
        buffer_base: i64,
        points: &mut Vec<DisplayPointSnapshot>,
    ) -> Self {
        #[inline]
        fn source_sort_key(point: &DisplayPointSnapshot) -> (LispCharPos1, i64, i64) {
            (point.buffer_pos, point.col, point.x)
        }
        #[inline]
        fn x_sort_key(point: &DisplayPointSnapshot) -> (i64, i64, LispCharPos1) {
            (point.x, point.col, point.buffer_pos)
        }
        enum MonotonicOrder<K> {
            Ascending(K),
            Unsorted,
        }
        impl<K: Ord> MonotonicOrder<K> {
            #[inline]
            fn observe(&mut self, key: K) {
                match self {
                    Self::Ascending(prev) if *prev <= key => *prev = key,
                    Self::Ascending(_) => *self = Self::Unsorted,
                    Self::Unsorted => {}
                }
            }
            #[inline]
            fn is_ascending(&self) -> bool {
                matches!(self, Self::Ascending(_))
            }
        }
        struct PointBounds {
            source_min: i64,
            source_max: i64,
            y_min: i64,
            y_max: i64,
            max_height: i64,
            min_x: i64,
            max_x: i64,
        }
        impl PointBounds {
            #[inline]
            fn from_first(point: &DisplayPointSnapshot) -> Self {
                let bp = point.buffer_pos.as_i64();
                Self {
                    source_min: bp,
                    source_max: bp,
                    y_min: point.y,
                    y_max: point.y,
                    max_height: point.height.max(1),
                    min_x: point.x,
                    max_x: point.x.saturating_add(point.width.max(1)),
                }
            }
            #[inline]
            fn include(&mut self, point: &DisplayPointSnapshot) {
                let bp = point.buffer_pos.as_i64();
                self.source_min = self.source_min.min(bp);
                self.source_max = self.source_max.max(bp);
                self.y_min = self.y_min.min(point.y);
                self.y_max = self.y_max.max(point.y);
                self.max_height = self.max_height.max(point.height.max(1));
                self.min_x = self.min_x.min(point.x);
                self.max_x = self.max_x.max(point.x.saturating_add(point.width.max(1)));
            }
        }

        let verify_points =
            (display_point_rows_mode() == DisplayPointRowsMode::Verify).then(|| {
                let mut original = points.clone();
                original.sort_by_key(|point| (point.buffer_pos, point.row, point.col, point.x));
                original
            });
        // Fuse row validation, source/x monotonicity detection, min/max bounds,
        // and compact PointCell encoding into one sequential pass over `points`.
        let (
            source_order,
            x_order,
            source_min,
            source_max,
            y_min,
            y_max,
            max_height,
            min_x,
            max_x,
            compact,
        ) = if let Some((first, rest)) = points.split_first() {
            assert!(first.row == row, "point row must match descriptor");
            let mut source_monotonic = MonotonicOrder::Ascending(source_sort_key(first));
            let mut x_monotonic = MonotonicOrder::Ascending(x_sort_key(first));
            let mut bounds = PointBounds::from_first(first);
            let mut compact = PointCell::encode(first, buffer_base, y).map(|cell| {
                let mut cells = Vec::with_capacity(points.len());
                cells.push(cell);
                cells
            });
            for point in rest {
                assert!(point.row == row, "point row must match descriptor");
                source_monotonic.observe(source_sort_key(point));
                x_monotonic.observe(x_sort_key(point));
                bounds.include(point);
                if let Some(ref mut cells) = compact {
                    match PointCell::encode(point, buffer_base, y) {
                        Some(cell) => cells.push(cell),
                        None => compact = None,
                    }
                }
            }
            let source_order = if source_monotonic.is_ascending() {
                PointOrder::Identity { len: points.len() }
            } else {
                PointOrder::for_points(points, source_sort_key)
            };
            let x_order = if x_monotonic.is_ascending() {
                PointOrder::Identity { len: points.len() }
            } else {
                PointOrder::for_points(points, x_sort_key)
            };
            (
                source_order,
                x_order,
                bounds.source_min,
                bounds.source_max,
                bounds.y_min,
                bounds.y_max,
                bounds.max_height,
                Some(bounds.min_x),
                Some(bounds.max_x),
                compact,
            )
        } else {
            (
                PointOrder::Identity { len: 0 },
                PointOrder::Identity { len: 0 },
                buffer_base,
                buffer_base,
                y,
                y,
                0,
                None,
                None,
                Some(Vec::new()),
            )
        };
        let cells = match compact {
            Some(cells) => {
                points.clear();
                Cells::Compact(cells.into())
            }
            None => Cells::Wide(std::mem::take(points).into()),
        };
        let frozen = Self {
            row,
            y,
            buffer_base,
            data: Arc::new(PointRowData {
                cells,
                source_order,
                x_order,
                original_y: y,
                original_base: buffer_base,
                source_min,
                source_max,
                y_min,
                y_max,
                max_height,
                min_x,
                max_x,
            }),
        };
        if let Some(original) = verify_points {
            assert_eq!(
                frozen.points().collect::<Vec<_>>(),
                original,
                "point rows verify: encoding changed authoritative geometry"
            );
        }
        frozen
    }

    #[inline]
    pub const fn row(&self) -> i64 {
        self.row
    }
    #[inline]
    pub const fn y(&self) -> i64 {
        self.y
    }
    #[inline]
    pub fn point_count(&self) -> usize {
        self.data.source_order.len()
    }
    #[inline]
    pub fn has_uniform_y(&self) -> bool {
        self.data.y_min == self.data.y_max
    }
    #[inline]
    pub fn max_height(&self) -> i64 {
        self.data.max_height
    }
    #[inline]
    pub fn min_x(&self) -> Option<i64> {
        self.data.min_x
    }
    /// Right edge including the insertion slot's minimum one-pixel extent.
    #[inline]
    pub fn max_x(&self) -> Option<i64> {
        self.data.max_x
    }
    #[inline]
    pub fn min_buffer_position(&self) -> Option<LispCharPos1> {
        (self.point_count() != 0).then(|| {
            LispCharPos1::new(
                shifted(
                    self.data.source_min,
                    self.data.original_base,
                    self.buffer_base,
                )
                .expect("validated point minimum"),
            )
        })
    }
    #[inline]
    pub fn max_buffer_position(&self) -> Option<LispCharPos1> {
        (self.point_count() != 0).then(|| {
            LispCharPos1::new(
                shifted(
                    self.data.source_max,
                    self.data.original_base,
                    self.buffer_base,
                )
                .expect("validated point maximum"),
            )
        })
    }
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_compact(&self) -> bool {
        matches!(self.data.cells, Cells::Compact(_))
    }

    /// Reject arithmetic overflow without narrowing, clamping or rewriting cells.
    pub fn try_replaced_placement(&self, row: i64, y: i64, delta_pos: i64) -> Option<Self> {
        let buffer_base = self.buffer_base.checked_add(delta_pos)?;
        for value in [self.data.source_min, self.data.source_max] {
            shifted(value, self.data.original_base, buffer_base)?;
        }
        for value in [self.data.y_min, self.data.y_max] {
            shifted(value, self.data.original_y, y)?;
        }
        Some(Self {
            row,
            y,
            buffer_base,
            data: Arc::clone(&self.data),
        })
    }

    /// The producer must establish representable i64 geometry before placement.
    pub fn replaced_placement(&self, row: i64, y: i64, delta_pos: i64) -> Self {
        self.try_replaced_placement(row, y, delta_pos)
            .expect("point placement fits i64")
    }

    #[inline]
    pub fn points(&self) -> DisplayPointRowIter<'_> {
        self.iter_order(&self.data.source_order)
    }

    /// The producer's original walk order, independent of source/x indexes.
    /// Fresh emitters retain this order when one source anchor draws repeatedly.
    #[inline]
    pub fn points_emission_order(
        &self,
    ) -> impl DoubleEndedIterator<Item = DisplayPointSnapshot> + ExactSizeIterator + '_ {
        (0..self.point_count()).map(|index| self.point(index))
    }

    #[inline]
    pub fn points_x_order(&self) -> DisplayPointRowIter<'_> {
        self.iter_order(&self.data.x_order)
    }

    /// Test-support view of the two frozen traversal orders.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn orders_for_test(&self) -> (&PointOrder, &PointOrder) {
        (&self.data.source_order, &self.data.x_order)
    }

    #[inline]
    #[doc(hidden)]
    pub fn iter_order<'a>(&'a self, order: &'a PointOrder) -> DisplayPointRowIter<'a> {
        DisplayPointRowIter {
            row: self,
            order,
            front: 0,
            back: order.len(),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn point(&self, index: usize) -> DisplayPointSnapshot {
        match &self.data.cells {
            Cells::Compact(cells) => {
                let cell = cells[index];
                DisplayPointSnapshot {
                    buffer_pos: LispCharPos1::new(
                        self.buffer_base + i64::from(cell.position_delta),
                    ),
                    role: match cell.role {
                        PointCellRole::Glyph => DisplayPointRole::Glyph,
                        PointCellRole::OverlaidMarker => DisplayPointRole::OverlaidMarker,
                        PointCellRole::InsertionBoundary => DisplayPointRole::InsertionBoundary,
                        PointCellRole::SyntheticBoundary => DisplayPointRole::SyntheticBoundary,
                        PointCellRole::OverlayString => DisplayPointRole::OverlayString,
                        PointCellRole::QueryAnchor => DisplayPointRole::QueryAnchor,
                    },
                    x: i64::from(cell.x),
                    y: self.y + i64::from(cell.y_offset),
                    width: i64::from(cell.width),
                    height: i64::from(cell.height),
                    row: self.row,
                    col: i64::from(cell.col),
                }
            }
            Cells::Wide(points) => {
                let mut point = points[index].clone();
                point.buffer_pos = LispCharPos1::new(
                    shifted(
                        point.buffer_pos.as_i64(),
                        self.data.original_base,
                        self.buffer_base,
                    )
                    .expect("validated point position"),
                );
                point.y =
                    shifted(point.y, self.data.original_y, self.y).expect("validated point y");
                point.row = self.row;
                point
            }
        }
    }

    /// First exact glyph in walk order, falling back to a marker slot.
    pub fn point_for_buffer_pos(&self, pos: LispCharPos1) -> Option<DisplayPointSnapshot> {
        if pos < self.min_buffer_position()? || pos > self.max_buffer_position()? {
            return None;
        }
        let order = &self.data.source_order;
        let mut lo = 0;
        let mut hi = order.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.point(order.get(mid)).buffer_pos < pos {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut marker = None;
        for index in lo..order.len() {
            let point = self.point(order.get(index));
            if point.buffer_pos != pos {
                break;
            }
            if point.role.is_position() {
                return Some(point);
            }
            if marker.is_none() {
                marker = Some(point);
            }
        }
        marker
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn shares_cells_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }
}

impl std::fmt::Debug for DisplayPointRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisplayPointRow")
            .field("row", &self.row)
            .field("y", &self.y)
            .field("buffer_base", &self.buffer_base)
            .field("point_count", &self.point_count())
            .field("compact", &self.is_compact())
            .finish()
    }
}

impl PartialEq for DisplayPointRow {
    fn eq(&self, other: &Self) -> bool {
        self.points().eq(other.points())
    }
}
impl Eq for DisplayPointRow {}

impl Iterator for DisplayPointRowIter<'_> {
    type Item = DisplayPointSnapshot;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        let point = self.row.point(self.order.get(self.front));
        self.front += 1;
        Some(point)
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}
impl DoubleEndedIterator for DisplayPointRowIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        Some(self.row.point(self.order.get(self.back)))
    }
}
impl ExactSizeIterator for DisplayPointRowIter<'_> {}

impl DisplayPointRows {
    pub fn from_points(points: Vec<DisplayPointSnapshot>) -> Self {
        let mut rows: BTreeMap<i64, Vec<DisplayPointSnapshot>> = BTreeMap::new();
        for point in points {
            rows.entry(point.row).or_default().push(point);
        }
        Self {
            rows: rows
                .into_values()
                .map(DisplayPointRow::from_points)
                .collect(),
        }
    }

    #[inline]
    pub fn point_count(&self) -> usize {
        self.rows.iter().map(DisplayPointRow::point_count).sum()
    }
    #[inline]
    pub fn row(&self, row: i64) -> Option<&DisplayPointRow> {
        self.rows
            .binary_search_by_key(&row, DisplayPointRow::row)
            .ok()
            .map(|index| &self.rows[index])
    }

    #[inline]
    pub fn iter_points(&self) -> DisplayPointRowsIter<'_> {
        self.iter_points_with_mode(point_row_iter_mode())
    }

    #[inline]
    #[doc(hidden)]
    pub fn iter_points_with_mode(&self, mode: PointRowIterMode) -> DisplayPointRowsIter<'_> {
        if mode == PointRowIterMode::On
            && let Some(remaining) = self.disjoint_point_count()
        {
            return DisplayPointRowsIter {
                rows: self,
                order: PointRowsIterOrder::Concat {
                    row_index: 0,
                    source_index: 0,
                },
                remaining,
            };
        }
        let mut heap = BinaryHeap::new();
        for (row_index, row) in self.rows.iter().enumerate() {
            if let Some(point) = row.points().next() {
                heap.push(Reverse((point.buffer_pos.as_i64(), row_index, 0)));
            }
        }
        DisplayPointRowsIter {
            rows: self,
            order: PointRowsIterOrder::Merge { heap },
            remaining: self.point_count(),
        }
    }

    /// Certify the current vector order without decoding or sorting points.
    /// Equal source endpoints retain the heap's lower-vector-index precedence.
    /// Empty rows have no interval. Do not cache this proof on a public vector
    /// that a producer can reorder or replace before the next immutable borrow.
    #[inline]
    #[doc(hidden)]
    pub fn disjoint_point_count(&self) -> Option<usize> {
        let mut previous_max = None;
        let mut count = 0;
        for row in &self.rows {
            let row_count = row.point_count();
            count += row_count;
            if row_count == 0 {
                continue;
            }
            let min = row.min_buffer_position()?.as_i64();
            let max = row.max_buffer_position()?.as_i64();
            if previous_max.is_some_and(|previous| previous > min) {
                return None;
            }
            previous_max = Some(max);
        }
        Some(count)
    }

    pub fn point_for_buffer_pos(&self, pos: LispCharPos1) -> Option<DisplayPointSnapshot> {
        let mut marker = None;
        for row in &self.rows {
            if let Some(point) = row.point_for_buffer_pos(pos) {
                if point.role.is_position() {
                    return Some(point);
                }
                if marker.is_none() {
                    marker = Some(point);
                }
            }
        }
        marker
    }
}

impl std::fmt::Debug for DisplayPointRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisplayPointRows")
            .field("row_count", &self.rows.len())
            .field("point_count", &self.point_count())
            .finish()
    }
}
impl PartialEq for DisplayPointRows {
    fn eq(&self, other: &Self) -> bool {
        self.iter_points().eq(other.iter_points())
    }
}
impl Eq for DisplayPointRows {}

/// Owned numeric traversal state over immutable shared cell arrays. A live
/// borrow prevents producer mutation; concurrent readers share no cursor state.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum PointRowsIterOrder {
    Merge {
        heap: BinaryHeap<Reverse<(i64, usize, usize)>>,
    },
    Concat {
        row_index: usize,
        source_index: usize,
    },
}

/// One immutable row-vector borrow with independent numeric traversal state.
/// This iterator owns neither Lisp values nor mutator-local caches.
pub struct DisplayPointRowsIter<'a> {
    rows: &'a DisplayPointRows,
    order: PointRowsIterOrder,
    remaining: usize,
}

impl Iterator for DisplayPointRowsIter<'_> {
    type Item = DisplayPointSnapshot;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let point = match &mut self.order {
            PointRowsIterOrder::Merge { heap } => {
                let Reverse((_, row_index, source_index)) = heap.pop()?;
                let row = &self.rows.rows[row_index];
                let point = row.point(row.data.source_order.get(source_index));
                let next = source_index + 1;
                if next < row.point_count() {
                    let next_point = row.point(row.data.source_order.get(next));
                    heap.push(Reverse((next_point.buffer_pos.as_i64(), row_index, next)));
                }
                point
            }
            PointRowsIterOrder::Concat {
                row_index,
                source_index,
            } => loop {
                let row = self.rows.rows.get(*row_index)?;
                if *source_index == row.point_count() {
                    *row_index += 1;
                    *source_index = 0;
                    continue;
                }
                let point = row.point(row.data.source_order.get(*source_index));
                *source_index += 1;
                break point;
            },
        };
        self.remaining -= 1;
        Some(point)
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl ExactSizeIterator for DisplayPointRowsIter<'_> {}
impl std::iter::FusedIterator for DisplayPointRowsIter<'_> {}

impl DisplayPointRowsIter<'_> {
    /// Test-support probe for the merge path's presence.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn uses_merge_order_for_test(&self) -> bool {
        matches!(self.order, PointRowsIterOrder::Merge { .. })
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum WindowDisplayPointIter<'a> {
    Flat(std::iter::Cloned<std::slice::Iter<'a, DisplayPointSnapshot>>),
    Rows(DisplayPointRowsIter<'a>),
}

impl<'a> WindowDisplayPointIter<'a> {
    #[inline]
    #[doc(hidden)]
    pub fn new(
        points: &'a [DisplayPointSnapshot],
        point_rows: Option<&'a DisplayPointRows>,
    ) -> Self {
        match point_rows {
            Some(rows) => Self::Rows(rows.iter_points()),
            None => Self::Flat(points.iter().cloned()),
        }
    }
}

impl Iterator for WindowDisplayPointIter<'_> {
    type Item = DisplayPointSnapshot;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Flat(points) => points.next(),
            Self::Rows(points) => points.next(),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Flat(points) => points.size_hint(),
            Self::Rows(points) => points.size_hint(),
        }
    }
}
impl ExactSizeIterator for WindowDisplayPointIter<'_> {}
impl std::iter::FusedIterator for WindowDisplayPointIter<'_> {}
