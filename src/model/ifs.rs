use std::hash::{Hash, Hasher};
use std::ops::Index;
use std::path::Iter;
use egui_winit::winit::dpi::Pixel;
use nalgebra::{Point3, Quaternion};
use serde::{Deserialize, Serialize};
use crate::model::camera::Camera;
use crate::model::iterator::Iterator;


#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct IFS {
    pub title: String,
    pub iterators: Vec<Iterator>,

    pub width : u32,
    pub height : u32,

    pub brightness: f64, //strictly >= 0
    pub gamma_inv: f64, //strictly >= 0
    pub gamma_thresh: f64, //strictly >= 0
    pub vibrancy: f64, //can be positive or negative
    pub background_color: [f32; 3],
    //camera settings struct
    pub camera: Camera,
    //render settings
    pub entropy: f32, // chance to reset on each iteration
    pub fuse: u32, // usually 20, number of iterations to discard before plotting
    pub stopping_sl: f32, //also known as target iteration level
    #[serde(skip)]
    pub pause_rendering: bool,
}

impl Hash for IFS {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // NOTE: Iterator's own Hash impl is deliberately identity-based (it is
        // a HashMap key, and its Eq compares ids only -- Hash and Eq must stay
        // consistent). So hash iterator *contents* here by hand; this hash is
        // what gates sending model updates to the render thread, and it has to
        // change when any edit changes.
        self.iterators.len().hash(state);
        for it in &self.iterators {
            it.id.hash(state);
            it.name.hash(state);
            it.transform.name.hash(state);
            it.transform.version.hash(state);
            it.transform.source_code.hash(state);

            // HashMaps iterate in arbitrary order; sort for a stable hash
            let mut real: Vec<_> = it.real_params.iter().collect();
            real.sort_by(|a, b| a.0.cmp(b.0));
            for (k, v) in real {
                k.hash(state);
                v.to_bits().hash(state);
            }
            let mut vec3: Vec<_> = it.vec3_params.iter().collect();
            vec3.sort_by(|a, b| a.0.cmp(b.0));
            for (k, v) in vec3 {
                k.hash(state);
                for c in v {
                    c.to_bits().hash(state);
                }
            }

            it.base_weight.to_bits().hash(state);
            it.color_speed.to_bits().hash(state);
            it.color_index.to_bits().hash(state);
            it.start_weight.to_bits().hash(state);
            it.opacity.to_bits().hash(state);
            it.mix.to_bits().hash(state);
            it.add.to_bits().hash(state);

            let mut weights: Vec<_> = it.weight_to.iter().map(|(k, w)| (k.id, w.to_bits())).collect();
            weights.sort();
            weights.hash(state);
        }
        self.width.hash(state);
        self.height.hash(state);
        self.camera.hash(state);
        self.entropy.to_bits().hash(state);
        self.fuse.hash(state);
        self.pause_rendering.hash(state);
        // display-only params: the engine applies these as buffer writes
        // without restarting accumulation
        self.brightness.to_bits().hash(state);
        self.gamma_inv.to_bits().hash(state);
        self.gamma_thresh.to_bits().hash(state);
        self.vibrancy.to_bits().hash(state);
        for c in &self.background_color {
            c.to_bits().hash(state);
        }
    }
}

impl IFS {
    pub fn get_hash(&self) -> u64 {
        let mut s = std::hash::DefaultHasher::new();
        self.hash(&mut s);
        s.finish()
    }
}

impl Default for IFS {
    fn default() -> Self {
        Self {
            title: String::from("Untitled"),
            iterators: vec!(Iterator::default()),
            width: 512,
            height: 512,
            brightness: 1.0,
            gamma_inv: 1.0,
            gamma_thresh: 0.0,
            vibrancy: 1.0,
            background_color: [0.0, 0.0, 0.0],
            camera: Camera::default(),
            entropy: 0.01,
            fuse: 20,
            stopping_sl: 15.0,
            pause_rendering: false,
        }
    }
}

//TODO--indexing an IFS should return the iterator with an id that matches i
/*
impl Index<usize> for IFS{
    type Output = Iterator;
    fn index<'a>(&'a self, i: usize) -> &Iterator{
        return Iterator::default()
    }
}*/

impl IFS{
    fn add_iterator(&mut self, new_iterator: Iterator, connect:bool){
        self.iterators.push(new_iterator);
        //let mut ni = &self.iterators.last().expect("JUST PUSHED");
        //let weight: f64 = if connect {1.0} else  {0.0};
        if connect{
            for it in &mut self.iterators {
                //new_iterator.weight_to[it] = 1.0;
                //it.weight_to[new_iterator] = 1.0;
            }
        }
    }

    pub fn cube_example() -> Self {
        // let mut ah_tchip = vec![];
        //
        // for i in 0..100 {
        //     let mut it = Iterator::default();
        //     it.color_index = (i as f32) / 100.0;
        //     ah_tchip.push(it);
        // }
        //
        // for i in 0..99 {
        //     let i = 99 - i;
        //     let next_in = ah_tchip[i].clone();
        //     // shouldn't this really be an id or something??
        //     let mut weight_to = &mut ah_tchip[i-1].weight_to;
        //     weight_to.insert(next_in, 1.0);
        // }

        Self{
            title: String::from("CUBE"),
            iterators: vec!(Iterator::default()),
            width: 512,
            height: 512,
            brightness: 1.0,
            gamma_inv: 1.0,
            gamma_thresh: 0.0,
            vibrancy: 1.0,
            background_color: [0.0, 0.0, 0.0],
            camera: Camera {
                position: Point3::new(1.5297344,  -2.8017617, -4.790808),
                // normalized: the direction-vector math assumes a unit quaternion
                orientation: Quaternion::new(0.71461225, -0.33977485, -0.060941823, 0.0).normalize(),
                fov: 60.0,
                aperture: 0.05413333333333333,
                focus_distance: 6.15,
                dof: 0.11666666666666672,
                ..Camera::default()
            },
            entropy: 0.01,
            fuse: 20,
            stopping_sl: 15.0,
            pause_rendering: false,
        }
    }
    fn dup_iterator(&mut self, mut original: Iterator, split_weights: bool) -> &Iterator{
        self.add_iterator(original.clone(), false);
        let mut dup = self.iterators.last().expect("JUST PUSHED");
        //for it in &mut self.iterators{
            //if w = it.weight_to[original] ...exists?
            //it.weight_to[dup] = w
       // }
        //for it in &mut dup.weight_to{
            //if w = it.weight_to[original] ...exists?
            //it.weight_to[dup] = w
        //}
        if split_weights{
            original.base_weight /= 2.0;
            //dup.base_weight = original.base_weight;
            //dup.weight_to[original] = 0.0;
            //original.weight_to[dup] = 0.0;
        }
        return dup
    }

    fn del_iterator(&mut self, it: Iterator){
        if !self.iterators.contains(&it){
            panic!("Unable to remove iterator with id {} from IFS", it.id);
        }
        //remove related anim channels

        //remove weights
        //for it2 in self.iterators{
            //it.weight_to.remove(it2);
            //it2.weight_to.remove(it);
        //}
        //self.iterators.remove(indexof(it))
    }

    //takes enumerable of transforms, for each iterator in self.iterators,,, set the transform to the next one in the list? idk
    //fn reload_transforms()
}