//! The FBX node transform.
//!
//! A model's local matrix is
//! `T · Roff · Rp · Rpre · R · Rpost⁻¹ · Rp⁻¹ · Soff · Sp · S · Sp⁻¹`.
//! [`NodeFrame`] holds everything but the animatable `T`, `R` and `S`, and
//! folds the formula into the translation, rotation and scale of a node.

use glam::{Quat, Vec3};

/// The static part of a model's local transform.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NodeFrame {
    /// `RotationOrder`: the order `Lcl Rotation`'s axes are applied in.
    pub rotation_order: i32,
    pub pre_rotation_deg: Vec3,
    pub post_rotation_deg: Vec3,
    pub rotation_offset: Vec3,
    pub rotation_pivot: Vec3,
    pub scaling_offset: Vec3,
    pub scaling_pivot: Vec3,
}

/// A rotation from FBX Euler angles in degrees. The order names the axes in
/// the order they are applied, so `XYZ` (0) is the matrix `Rz · Ry · Rx`.
pub(crate) fn euler_rotation(deg: Vec3, order: i32) -> Quat {
    let x = Quat::from_rotation_x(deg.x.to_radians());
    let y = Quat::from_rotation_y(deg.y.to_radians());
    let z = Quat::from_rotation_z(deg.z.to_radians());
    match order {
        1 => y * z * x, // XZY
        2 => x * z * y, // YZX
        3 => z * x * y, // YXZ
        4 => y * x * z, // ZXY
        5 => x * y * z, // ZYX
        _ => z * y * x, // XYZ; SphericXYZ (6) has no Euler form.
    }
}

/// The Euler angles in degrees, in the default `XYZ` order, of a rotation:
/// the inverse of [`euler_rotation`] with order 0.
pub(crate) fn euler_degrees(rotation: Quat) -> Vec3 {
    let (z, y, x) = rotation.to_euler(glam::EulerRot::ZYX);
    Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
}

impl NodeFrame {
    /// The node's rotation for an `Lcl Rotation` value: pre- and
    /// post-rotation are always in `XYZ` order.
    pub fn rotation(&self, lcl_deg: Vec3) -> Quat {
        euler_rotation(self.pre_rotation_deg, 0)
            * euler_rotation(lcl_deg, self.rotation_order)
            * euler_rotation(self.post_rotation_deg, 0).inverse()
    }

    /// The node's translation, which the offsets and pivots move.
    pub fn translation(&self, lcl: Vec3, rotation: Quat, scale: Vec3) -> Vec3 {
        let about_scaling_pivot =
            self.scaling_offset + self.scaling_pivot - scale * self.scaling_pivot;
        lcl + self.rotation_offset
            + self.rotation_pivot
            + rotation * (about_scaling_pivot - self.rotation_pivot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat4;

    #[test]
    fn xyz_order_applies_x_first() {
        // X then Z, 90 degrees each: +Y goes to +Z, which Z leaves alone.
        let q = euler_rotation(Vec3::new(90.0, 0.0, 90.0), 0);
        assert!((q * Vec3::Y).abs_diff_eq(Vec3::Z, 1e-5));
    }

    #[test]
    fn euler_degrees_inverts_the_default_order() {
        let q = euler_rotation(Vec3::new(30.0, -40.0, 120.0), 0);
        let back = euler_rotation(euler_degrees(q), 0);
        assert!(q.dot(back).abs() > 1.0 - 1e-6);
    }

    #[test]
    fn pivots_and_offsets_follow_the_fbx_formula() {
        let frame = NodeFrame {
            rotation_order: 3,
            pre_rotation_deg: Vec3::new(-90.0, 0.0, 0.0),
            post_rotation_deg: Vec3::new(10.0, 20.0, 30.0),
            rotation_offset: Vec3::new(1.0, 2.0, 3.0),
            rotation_pivot: Vec3::new(-4.0, 5.0, 6.0),
            scaling_offset: Vec3::new(0.5, -0.5, 0.25),
            scaling_pivot: Vec3::new(7.0, -8.0, 9.0),
        };
        let lcl_t = Vec3::new(10.0, 11.0, 12.0);
        let lcl_r = Vec3::new(15.0, 25.0, 35.0);
        let s = Vec3::new(2.0, 3.0, -1.0);

        let t = Mat4::from_translation;
        let expected = t(lcl_t)
            * t(frame.rotation_offset)
            * t(frame.rotation_pivot)
            * Mat4::from_quat(frame.rotation(lcl_r))
            * t(-frame.rotation_pivot)
            * t(frame.scaling_offset)
            * t(frame.scaling_pivot)
            * Mat4::from_scale(s)
            * t(-frame.scaling_pivot);

        let rotation = frame.rotation(lcl_r);
        let actual = Mat4::from_scale_rotation_translation(
            s,
            rotation,
            frame.translation(lcl_t, rotation, s),
        );
        assert!(actual.abs_diff_eq(expected, 1e-3));
    }
}
