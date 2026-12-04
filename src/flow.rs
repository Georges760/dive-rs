//! Rows and columns for the two viewers.
//!
//! They share out their room as the viewers are drawn for: each child in
//! turn takes what it wants of what is left, the growing children share the
//! rest, and no child is given more than there is. A child with less room
//! than its content is squeezed and cut, its parent keeps its size: blit's
//! own rows and columns would rather overflow, which puts the panels past
//! the edge of a narrow window or terminal.

use blit::{Axis, Context, Fit, LayoutCx, NodeId, Scalar};
use blit_widget::layout::{Align, Justify, Sizing};

pub use blit_widget::layout::flex::{item, Item};

/// A row or a column of children.
#[derive(Clone, Copy, Debug)]
pub struct Flow<T> {
    axis: Axis,
    gap: T,
    align: Align,
    justify: Justify,
}

pub fn row<T: Scalar>() -> Flow<T> {
    Flow::new(Axis::Horizontal)
}

pub fn column<T: Scalar>() -> Flow<T> {
    Flow::new(Axis::Vertical)
}

impl<T: Scalar> Flow<T> {
    fn new(axis: Axis) -> Self {
        Self {
            axis,
            gap: T::ZERO,
            align: Align::Start,
            justify: Justify::Start,
        }
    }

    pub fn gap(mut self, gap: T) -> Self {
        self.gap = gap;
        self
    }

    /// Where the children sit across the flow.
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Where the children sit along the flow, when there is room to spare.
    pub fn justify(mut self, justify: Justify) -> Self {
        self.justify = justify;
        self
    }

    /// How `child` asks for room along `axis`: an exact size set on the
    /// child itself wins over its item.
    fn sizing<C: Context<Scalar = T>>(
        &self,
        cx: &LayoutCx<'_, C, Item<T>>,
        child: NodeId,
        axis: Axis,
    ) -> Sizing<T> {
        let item = cx.item(child);
        cx.fixed_extent(child, axis)
            .map_or(item.sizing(axis), Sizing::Fixed)
    }
}

impl<C: Context<Scalar = T>, T: Scalar> blit::Layout<C> for Flow<T> {
    type Item = Item<T>;

    fn fit(&self, cx: &mut LayoutCx<'_, C, Item<T>>, axis: Axis) -> Fit<T> {
        let mut wanted = T::ZERO;
        let mut count = 0;
        for child in cx.children() {
            let sizing = self.sizing(cx, child, axis);
            let child_wanted = match sizing {
                Sizing::Fixed(size) => size.max(T::ZERO),
                Sizing::Percent(_) => T::ZERO,
                // Growing along the flow, it takes all the room there is
                Sizing::Grow { .. } if axis == self.axis => sizing.clamp(T::UNBOUNDED),
                _ => sizing.clamp(cx.fit(child, axis).natural),
            };
            wanted = match axis == self.axis {
                true => wanted.endpoint(child_wanted),
                false => wanted.max(child_wanted),
            };
            count += 1;
        }
        if axis == self.axis && count > 1 {
            wanted = wanted.endpoint(self.gap.max(T::ZERO).repeat(count - 1));
        }
        // No minimum: with less room, the children are squeezed
        Fit::new(T::ZERO, wanted)
    }

    fn distribute(&self, cx: &mut LayoutCx<'_, C, Item<T>>, axis: Axis, extent: T) {
        if axis == self.axis {
            self.distribute_along(cx, extent);
        } else {
            self.distribute_across(cx, axis, extent);
        }
    }
}

impl<T: Scalar> Flow<T> {
    fn distribute_along<C: Context<Scalar = T>>(
        &self,
        cx: &mut LayoutCx<'_, C, Item<T>>,
        extent: T,
    ) {
        let axis = self.axis;
        let gap = self.gap.max(T::ZERO);
        let count = cx.children().count();
        if count == 0 {
            return;
        }
        let gaps = gap.repeat(count - 1);
        let pool = (extent - gaps).max(T::ZERO);

        // The growing children keep their minimum, the others take in turn
        // what they want of what is left
        let mut remaining = pool;
        let mut weights = 0.0;
        for child in cx.children() {
            if let Sizing::Grow { min, .. } = self.sizing(cx, child, axis) {
                remaining = (remaining - min.max(T::ZERO)).max(T::ZERO);
                weights += cx.item(child).weight;
            }
        }
        let mut percentages = 0.0;
        for child in cx.children() {
            let sizing = self.sizing(cx, child, axis);
            let size = match sizing {
                Sizing::Grow { .. } => continue,
                Sizing::Fixed(size) => size.max(T::ZERO),
                Sizing::Percent(fraction) => {
                    T::allocate(&mut percentages, pool.to_f32() * fraction)
                }
                Sizing::Fit { min, max } => {
                    let min = min.max(T::ZERO);
                    let room = max.max(min).min(remaining).max(min);
                    cx.fit(child, axis).natural.clamp(min, room)
                }
            };
            let size = cx.set_extent(child, size);
            remaining = (remaining - size).max(T::ZERO);
        }

        // What is left goes to the growing children, by weight
        let unit = if weights > 0.0 {
            remaining.to_f32() / weights
        } else {
            0.0
        };
        let mut allocation = 0.0;
        for child in cx.children() {
            let Sizing::Grow { min, max } = self.sizing(cx, child, axis) else {
                continue;
            };
            let min = min.max(T::ZERO);
            let share = T::allocate(&mut allocation, unit * cx.item(child).weight);
            cx.set_extent(child, min.endpoint(share).min(max.max(min)));
        }

        let used = cx
            .children()
            .fold(T::ZERO, |used, child| used + axis.extent(cx.size(child)));
        let spare = (extent - used - gaps).max(T::ZERO);
        let (start, mut spacing, between) = justify(self.justify, spare, count);
        let mut cursor = start;
        for child in cx.children() {
            cx.set_offset(child, cursor + T::from_f32(spacing));
            cursor += axis.extent(cx.size(child)) + gap;
            spacing += between;
        }
    }

    fn distribute_across<C: Context<Scalar = T>>(
        &self,
        cx: &mut LayoutCx<'_, C, Item<T>>,
        axis: Axis,
        extent: T,
    ) {
        for child in cx.children() {
            let sizing = self.sizing(cx, child, axis);
            let size = match (sizing, self.align) {
                (Sizing::Fixed(size), _) => size.max(T::ZERO),
                (Sizing::Percent(fraction), _) => T::allocate(&mut 0.0, extent.to_f32() * fraction),
                (Sizing::Grow { .. }, _) | (Sizing::Fit { .. }, Align::Stretch) => {
                    sizing.clamp(extent)
                }
                (Sizing::Fit { min, max }, _) => {
                    let min = min.max(T::ZERO);
                    let room = max.max(min).min(extent).max(min);
                    cx.fit(child, axis).natural.clamp(min, room)
                }
            };
            let size = cx.set_extent(child, size);
            let offset = match self.align {
                Align::Start | Align::Stretch => T::ZERO,
                Align::Center => T::ZERO.lerp((extent - size).max(T::ZERO), 0.5),
                Align::End => (extent - size).max(T::ZERO),
            };
            cx.set_offset(child, offset);
        }
    }
}

/// Where the first child starts, the space before it, and the space added
/// between each child, for `spare` room along the flow.
fn justify<T: Scalar>(justify: Justify, spare: T, count: usize) -> (T, f32, f32) {
    match justify {
        Justify::Start => (T::ZERO, 0.0, 0.0),
        Justify::Center => (T::ZERO.lerp(spare, 0.5), 0.0, 0.0),
        Justify::End => (spare, 0.0, 0.0),
        Justify::SpaceBetween if count > 1 => (T::ZERO, 0.0, spare.to_f32() / (count - 1) as f32),
        Justify::SpaceAround if count != 0 => {
            let space = spare.to_f32() / count as f32;
            (T::ZERO, space / 2.0, space)
        }
        Justify::SpaceEvenly if count != 0 => {
            let space = spare.to_f32() / (count + 1) as f32;
            (T::ZERO, space, space)
        }
        _ => (T::ZERO, 0.0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use blit::input::Input;
    use blit::{FrameInfo, Scope, Size, Tree, Ui};

    use super::*;

    /// The widths of `children`, each wanting a width and sized by its
    /// item, in a row `width` wide.
    fn widths(width: f32, children: &[(f32, Sizing<f32>)]) -> Vec<f32> {
        let mut tree = Tree::<()>::default();
        let info = FrameInfo::new(Size::new(width, 10.0));
        tree.build(
            &mut (),
            info,
            Duration::ZERO,
            Input::None,
            |ui: Ui<'_, ()>| {
                let mut flow = ui.layout(row());
                for (key, &(natural, sizing)) in children.iter().enumerate() {
                    flow.child_in(Scope::ROOT, key)
                        .item(item().width(sizing))
                        .measure(move |_, bounds| bounds.constrain(Size::new(natural, 10.0)));
                }
            },
        );
        tree.layout(&mut ());
        (0..children.len())
            .map(|key| {
                let id = tree.find(Scope::ROOT, key).unwrap();
                tree.area(id).unwrap().width
            })
            .collect()
    }

    #[test]
    fn children_take_in_turn_what_they_want_of_what_is_left() {
        let fit = Sizing::fit();
        assert_eq!(
            widths(100.0, &[(50.0, fit), (40.0, fit), (30.0, fit)]),
            [50.0, 40.0, 10.0]
        );
        assert_eq!(
            widths(100.0, &[(80.0, fit), (40.0, fit), (30.0, fit)]),
            [80.0, 20.0, 0.0]
        );
    }

    #[test]
    fn growing_children_share_what_is_left() {
        let (fit, grow) = (Sizing::fit(), Sizing::grow());
        assert_eq!(
            widths(100.0, &[(70.0, grow), (40.0, fit), (10.0, grow)]),
            [30.0, 40.0, 30.0]
        );
        // Nothing is left for them
        assert_eq!(widths(100.0, &[(70.0, grow), (140.0, fit)]), [0.0, 100.0]);
    }
}
