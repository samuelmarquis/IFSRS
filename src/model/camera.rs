use std::hash::{Hash, Hasher};
use crate::rendering::gpu_structs::CameraStruct;
use nalgebra::{Matrix4, Vector3, Quaternion, UnitQuaternion, Point3, Vector4, convert, Rotation3};
use serde::{Deserialize, Serialize};
use crate::util::math_extensions::{transform_vector, to_radians};
#[derive(Serialize, Deserialize)]
pub enum ProjectionType {
    Perspective
}


#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Camera {
    pub position: Point3<f64>,
    pub orientation: Quaternion<f64>,
    pub right_direction: Vector3<f64>,
    pub up_direction: Vector3<f64>,
    pub forward_direction: Vector3<f64>,

    pub fov: f64,
    pub aperture: f64,
    pub focus_distance: f64,
    pub dof: f64,

    //pub projection_type: ProjectionType,
}

impl Hash for Camera {
    fn hash<H: Hasher>(&self, state: &mut H) {
        unsafe {
            std::mem::transmute::<Point3<f64>, [u64; 3]>(self.position).hash(state);
            std::mem::transmute::<Quaternion<f64>, [u64; 4]>(self.orientation).hash(state);
        }
        self.fov.to_bits().hash(state);
        self.aperture.to_bits().hash(state);
        self.focus_distance.to_bits().hash(state);
        self.dof.to_bits().hash(state);
    }
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            position: Point3::new(0.0, 0.0, 0.0),
            orientation: Quaternion::identity(),

            right_direction: Vector3::new(1.0, 0.0, 0.0),
            up_direction: Vector3::new(0.0, 1.0, 0.0),
            forward_direction: Vector3::new(0.0, 0.0, 1.0),


            fov: 60.0,
            aperture: 0.0,
            focus_distance: 10.0,
            dof: 0.25,
            // projection_type: ProjectionType::Perspective,
        }
    }
}

impl Camera {
    pub(crate) fn get_view_projection_matrix(&self, ) -> [[f32;4];4] {
        let view = Matrix4::look_at_rh(
            &self.position,
            &(self.position - self.forward_direction),
            &(-self.up_direction)
        );
        let projection = Matrix4::new_perspective(
            1.0,
            to_radians(1.0+(self.fov % 179.0)),
            0.001,
            f64::MAX
        );
        (projection * view).map(|e| e as f32).into()
    }

    //POTENTIAL BUG LURKING HERE.
    //When this gets called, we SET, not update.
    //I.E., a 90 degree rotation about the X axis
    //followed by a -90 degree rotation about the X axis
    //results in the camera having a -90 degree rotation
    //about the X axis. They do NOT cancel out.
    pub(crate) fn update_direction_vectors(&mut self){
        self.right_direction = transform_vector(&Vector3::new(1.0, 0.0, 0.0), &self.orientation);
        self.up_direction = transform_vector(&Vector3::new(0.0, 1.0, 0.0), &self.orientation);
        self.forward_direction = transform_vector(&Vector3::new(0.0, 0.0, 1.0), &self.orientation);
    }

    pub fn translate(&mut self, translate_vector: Vector3<f64>){
        self.position += self.right_direction * translate_vector.x
                      + self.up_direction * translate_vector.y
                      + self.forward_direction * translate_vector.z;
    }

    /// Rotates the camera orientation by Euler angle (yaw, pitch, roll)
    /// deltas in radians, in camera-local space (ported from IFSRenderer's
    /// Camera.Rotate, which matches .NET's CreateFromYawPitchRoll: the
    /// composed rotation is yaw-about-Y * pitch-about-X * roll-about-Z).
    pub fn rotate(&mut self, ypr: Vector3<f64>) {
        let rotq = (UnitQuaternion::from_axis_angle(&Vector3::y_axis(), ypr.x)
            * UnitQuaternion::from_axis_angle(&Vector3::x_axis(), ypr.y)
            * UnitQuaternion::from_axis_angle(&Vector3::z_axis(), ypr.z))
            .into_inner();
        self.orientation = (self.orientation * rotq).normalize();
        self.update_direction_vectors();
    }

    /// Orbits the camera around a pivot point while keeping it aimed at the
    /// pivot (ported from IFSRenderer's Camera.OrbitAround).
    pub fn orbit_around(&mut self, pivot: Point3<f64>, ypr: Vector3<f64>) {
        let distance = (self.position - pivot).norm();
        self.rotate(ypr);
        self.position = pivot - self.forward_direction * distance;
    }

    pub fn create_camera_struct(&mut self) -> CameraStruct {
        self.update_direction_vectors();

        let pos: Vector4<f32> = convert(self.position.coords.push(1.0));
        let forward: Vector4<f32> = convert(self.forward_direction.push(1.0));
        let focus: Vector4<f32> = convert((self.position + self.focus_distance * self.forward_direction).coords.push(0.0));

        CameraStruct {
            view_proj_mat: self.get_view_projection_matrix(),
            position: pos.into(),
            forward: forward.into(),
            focus_point: focus.into(),
            aperture: self.aperture as f32,
            focus_distance: self.focus_distance as f32,
            depth_of_field: self.dof as f32,
            projection_type: 0, // TODO: never forget 🦅🦅🎇🎆
        }
    }
}
