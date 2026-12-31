//! Geometry primitives shared by layout, paint and UI hit testing.
//!
//! Layout works in logical CSS pixels (`f32`); rasterization multiplies by the
//! viewport `scale_factor` only at paint/present time.

use serde::{Deserialize, Serialize};

/// A 2D point in logical pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    /// Origin `(0, 0)`.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Construct a point.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Translate by `(dx, dy)`.
    #[must_use]
    pub const fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }
}

/// A 2D size in logical pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    /// Zero size.
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
    };

    /// Construct a size.
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    /// Whether either dimension is non-positive.
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Area in square logical pixels (clamped at zero).
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }
}

/// Per-edge lengths, e.g. border widths, margins, paddings or CSS insets.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeSizes {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeSizes {
    /// All edges zero.
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Construct edge sizes.
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Uniform edge size on all four sides.
    pub const fn uniform(size: f32) -> Self {
        Self {
            top: size,
            right: size,
            bottom: size,
            left: size,
        }
    }

    /// Sum of left and right edges.
    pub const fn horizontal(self) -> f32 {
        self.left + self.right
    }

    /// Sum of top and bottom edges.
    pub const fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

/// An axis-aligned rectangle in logical pixels.
///
/// `x`/`y` is the top-left corner; `width`/`height` extend right/down.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// Empty rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Construct a rectangle from its top-left corner and size.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Construct a rectangle from an origin and size.
    pub const fn from_size(origin: Point, size: Size) -> Self {
        Self {
            x: origin.x,
            y: origin.y,
            width: size.width,
            height: size.height,
        }
    }

    /// Right edge (`x + width`).
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// Top-left corner.
    pub const fn origin(self) -> Point {
        Point::new(self.x, self.y)
    }

    /// Width and height as a [`Size`].
    pub const fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    /// Whether the rectangle has non-positive width or height.
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Area in square logical pixels (clamped at zero).
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Point containment using half-open bounds: `[x, right) x [y, bottom)`.
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    /// Intersection with `other`, or `None` when they do not overlap.
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some(Self::new(x0, y0, x1 - x0, y1 - y0))
        }
    }

    /// Smallest rectangle containing both `self` and `other`.
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Shrink the rectangle inward by the given edge amounts (CSS inset
    /// semantics: positive values move the edges inward). Dimensions clamp at
    /// zero.
    pub fn inset(self, edges: EdgeSizes) -> Self {
        Self {
            x: self.x + edges.left,
            y: self.y + edges.top,
            width: (self.width - edges.left - edges.right).max(0.0),
            height: (self.height - edges.top - edges.bottom).max(0.0),
        }
    }

    /// Translate by `(dx, dy)`.
    #[must_use]
    pub const fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }
}

/// Elliptical radii for a single rounded corner.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CornerRadii {
    /// Horizontal radius.
    pub x: f32,
    /// Vertical radius.
    pub y: f32,
}

impl CornerRadii {
    /// Zero radius (square corner).
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Construct corner radii.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Whether both radii are zero.
    pub fn is_zero(self) -> bool {
        self.x <= 0.0 && self.y <= 0.0
    }
}

/// Border radii for all four corners, clockwise from top-left.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BorderRadii {
    pub top_left: CornerRadii,
    pub top_right: CornerRadii,
    pub bottom_right: CornerRadii,
    pub bottom_left: CornerRadii,
}

impl BorderRadii {
    /// Square corners.
    pub const ZERO: Self = Self {
        top_left: CornerRadii::ZERO,
        top_right: CornerRadii::ZERO,
        bottom_right: CornerRadii::ZERO,
        bottom_left: CornerRadii::ZERO,
    };

    /// Uniform circular radius on all corners.
    pub const fn uniform(radius: f32) -> Self {
        let corner = CornerRadii::new(radius, radius);
        Self {
            top_left: corner,
            top_right: corner,
            bottom_right: corner,
            bottom_left: corner,
        }
    }

    /// Whether all corner radii are zero.
    pub fn is_zero(self) -> bool {
        self.top_left.is_zero()
            && self.top_right.is_zero()
            && self.bottom_right.is_zero()
            && self.bottom_left.is_zero()
    }
}

/// A 2D affine transform.
///
/// Stored as the six meaningful entries of the matrix
///
/// ```text
/// | a c e |
/// | b d f |
/// | 0 0 1 |
/// ```
///
/// so a point maps to `(a*x + c*y + e, b*x + d*y + f)`. [`std::ops::Mul`]
/// composes transforms in matrix order: `(self * other).transform_point(p)` is
/// `self.transform_point(other.transform_point(p))`.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Affine2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine2D {
    /// Identity transform.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Construct from matrix entries.
    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    /// Translation by `(tx, ty)`.
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    /// Non-uniform scale by `(sx, sy)`.
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Clockwise rotation by `radians` (y-axis pointing down).
    pub fn rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Compose transforms in matrix order. Equivalent to `self * other`.
    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, other: Self) -> Self {
        std::ops::Mul::mul(self, other)
    }

    /// Transform a point (includes translation).
    pub fn transform_point(self, point: Point) -> Point {
        Point::new(
            self.a * point.x + self.c * point.y + self.e,
            self.b * point.x + self.d * point.y + self.f,
        )
    }

    /// Transform a direction vector (ignores translation).
    pub fn transform_vec(self, vector: Point) -> Point {
        Point::new(
            self.a * vector.x + self.c * vector.y,
            self.b * vector.x + self.d * vector.y,
        )
    }

    /// Transform a rectangle into its axis-aligned bounding box.
    #[inline]
    pub fn transform_rect(self, rect: Rect) -> Rect {
        if self.b == 0.0
            && self.c == 0.0
            && rect.x.is_finite()
            && rect.y.is_finite()
            && rect.width.is_finite()
            && rect.height.is_finite()
        {
            let x0 = self.a * rect.x + self.e;
            let x1 = self.a * rect.right() + self.e;
            let y0 = self.d * rect.y + self.f;
            let y1 = self.d * rect.bottom() + self.f;
            let min_x = x0.min(x1);
            let max_x = x0.max(x1);
            let min_y = y0.min(y1);
            let max_y = y0.max(y1);
            return Rect::new(min_x, min_y, max_x - min_x, max_y - min_y);
        }
        let corners = [
            Point::new(rect.x, rect.y),
            Point::new(rect.right(), rect.y),
            Point::new(rect.right(), rect.bottom()),
            Point::new(rect.x, rect.bottom()),
        ];
        let p0 = self.transform_point(corners[0]);
        let p1 = self.transform_point(corners[1]);
        let p2 = self.transform_point(corners[2]);
        let p3 = self.transform_point(corners[3]);
        let min_x = p0.x.min(p1.x).min(p2.x).min(p3.x);
        let min_y = p0.y.min(p1.y).min(p2.y).min(p3.y);
        let max_x = p0.x.max(p1.x).max(p2.x).max(p3.x);
        let max_y = p0.y.max(p1.y).max(p2.y).max(p3.y);
        Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }
}

impl std::ops::Mul for Affine2D {
    type Output = Self;

    /// Matrix multiplication `self * other`.
    fn mul(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "{a} != {b}");
    }

    #[test]
    fn rect_edges_and_containment() {
        let r = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert_eq!(r.right(), 110.0);
        assert_eq!(r.bottom(), 70.0);
        assert!(r.contains(Point::new(10.0, 20.0)));
        assert!(r.contains(Point::new(109.9, 69.9)));
        assert!(!r.contains(Point::new(110.0, 70.0)));
        assert!(!r.contains(Point::new(9.9, 20.0)));
        assert!(!Rect::ZERO.contains(Point::ZERO));
    }

    #[test]
    fn rect_intersect_union_inset() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let b = Rect::new(50.0, 60.0, 100.0, 100.0);
        let inter = a.intersect(b).unwrap();
        assert_eq!(inter, Rect::new(50.0, 60.0, 50.0, 40.0));
        assert!(a.intersect(Rect::new(200.0, 0.0, 10.0, 10.0)).is_none());
        assert!(a.intersect(Rect::new(100.0, 0.0, 10.0, 10.0)).is_none());
        assert_eq!(a.union(b), Rect::new(0.0, 0.0, 150.0, 160.0));

        let inset = Rect::new(10.0, 10.0, 100.0, 80.0).inset(EdgeSizes::new(5.0, 10.0, 15.0, 20.0));
        assert_eq!(inset, Rect::new(30.0, 15.0, 70.0, 60.0));
        let over = Rect::new(0.0, 0.0, 10.0, 10.0).inset(EdgeSizes::uniform(20.0));
        assert_eq!(over.width, 0.0);
        assert_eq!(over.height, 0.0);
    }

    #[test]
    fn affine_compose_and_transform() {
        let t = Affine2D::translate(10.0, 20.0);
        let s = Affine2D::scale(2.0, 3.0);
        let composed = t.mul(s);
        let p = composed.transform_point(Point::new(1.0, 2.0));
        approx(p.x, 12.0);
        approx(p.y, 26.0);

        let rect = composed.transform_rect(Rect::new(0.0, 0.0, 10.0, 10.0));
        approx(rect.x, 10.0);
        approx(rect.y, 20.0);
        approx(rect.width, 20.0);
        approx(rect.height, 30.0);

        let id = Affine2D::IDENTITY * composed;
        approx(id.e, 10.0);
        approx(id.d, 3.0);
    }

    #[test]
    fn affine_axis_aligned_transform_rect_matches_corner_bounds() {
        let t = Affine2D::new(-2.0, 0.0, 0.0, 0.5, 7.0, -3.0);
        let rect = Rect::new(4.0, 8.0, 10.0, 6.0);
        let out = t.transform_rect(rect);
        approx(out.x, -21.0);
        approx(out.y, 1.0);
        approx(out.width, 20.0);
        approx(out.height, 3.0);
        let rotated = Affine2D::rotate(0.3);
        let rotated_out = rotated.transform_rect(rect);
        assert!(rotated_out.width > 0.0 && rotated_out.height > 0.0);
    }

    #[test]
    fn affine_rotation_quarter_turn() {
        let r = Affine2D::rotate(std::f32::consts::FRAC_PI_2);
        let p = r.transform_point(Point::new(1.0, 0.0));
        approx(p.x, 0.0);
        approx(p.y, 1.0);
    }
}
