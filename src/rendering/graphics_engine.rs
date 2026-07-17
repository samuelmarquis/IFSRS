use std::borrow::Cow;
use std::fs;
use std::iter::Iterator;
use std::mem::size_of;
use std::num::NonZeroU32;
use std::path::Iter;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;
use egui::TextureId;
use egui_wgpu::RenderState;
use futures::stream::iter;
use wgpu::*;
use wgpu::BufferBindingType::{Storage, Uniform};
use wgpu::TextureFormat::Rgba8UnormSrgb;
use wgpu::util::{BufferInitDescriptor, DeviceExt};
use crate::model::ifs::IFS;
use crate::model::transform::Transform;
use crate::rendering::gpu_structs::*;
use crate::rendering::pipeline_compute::*;
use crate::rendering::pipeline_render::Render;


pub struct GraphicsEngine {
    pub compute_pipeline: Compute,
    pub render_pipeline: Render,
    pub shader: ShaderModule,

    ifs_rx: Receiver<IFS>,
    /// The one egui texture id the viewport ever gets. On resize the underlying
    /// wgpu texture is swapped in place via update_egui_texture_from_wgpu_texture,
    /// so nothing leaks and the UI never needs to learn a new id.
    texture_id: TextureId,
    /// The WGSL source the current pipelines were compiled from. Shader and
    /// pipeline rebuilds only happen when the generated source actually changes.
    shader_src: String,
    dispatch_count: i32,
    /// Iterations per invocation per dispatch. Adapted every dispatch to hit
    /// the frame-time budget (ported from IFSRenderer's AdjustWorkloadSize):
    /// small while interacting so resets repopulate fast, huge once idle.
    invocation_iters: i32,
    /// Total kernel iterations accumulated into the current histogram; feeds
    /// the tonemap's density normalizer.
    total_iterations: u64,
    model: IFS,
}

// create texture view, create shader, create render_pipeline,
// per frame, create encoder, create render pass (can this be reused?), and submit to queue

//TODO: NOT CONST
pub const HISTOGRAM_WIDTH: usize = 1920;
pub const HISTOGRAM_HEIGHT: usize = 1080;
pub const MAX_ITERATORS : usize =	100;
pub const MAX_PARAMS : usize = (2 * MAX_ITERATORS);
pub const MAX_PALETTE_COLORS : usize = 256;
pub const MAX_XAOS : usize = (MAX_ITERATORS * MAX_ITERATORS);

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Zeroable, bytemuck::Pod)]
struct Color([f32; 4]);

impl GraphicsEngine {
    pub fn new_engine(wgpu: &RenderState, ifs_rx: Receiver<IFS>, app_tx: SyncSender<TextureId>) -> Self {
        // surface validation errors loudly instead of relying on log filters
        wgpu.device.on_uncaptured_error(std::sync::Arc::new(|e| {
            eprintln!("WGPU ERROR: {e}");
        }));

        let shader_desc = wgpu::include_wgsl!("ifs_kernel.wgsl");
        let shader = wgpu.device.create_shader_module(shader_desc);

        let compute = Compute::init(wgpu, &shader);

        // TODO: unfuck that lol
        let render = Render::init(wgpu, &shader, compute.bind_group_layout.clone(), compute.bind_group.clone(), (1920, 1080));

        // Register the viewport texture exactly once and hand the id to the UI.
        let tex_id = wgpu.renderer.write().register_native_texture(&wgpu.device, &render.texture_view, FilterMode::Nearest);
        let _ = app_tx.try_send(tex_id);

        Self {
            compute_pipeline: compute,
            render_pipeline: render,
            shader,
            ifs_rx,
            texture_id: tex_id,
            shader_src: String::new(),
            dispatch_count: 0,
            invocation_iters: 500,
            total_iterations: 0,
            model: Default::default(),
        }
    }

    pub fn render(&mut self, wgpu: &RenderState) {
        // Grab the newest model if there is one. While paused, block (with a
        // timeout) instead of spinning, since there is nothing else to do.
        let incoming = if self.model.pause_rendering {
            self.ifs_rx.recv_timeout(Duration::from_millis(100)).ok()
        } else {
            self.ifs_rx.try_recv().ok()
        };
        if let Some(mut model) = incoming {
            println!("updating model");
            self.update_model(wgpu, &mut model);
            self.model = model;
        }
        if self.model.pause_rendering {
            return;
        }

        // include this dispatch's contribution so the tonemap normalizer
        // matches what the histogram will contain when the display pass reads it
        self.total_iterations += (self.invocation_iters as u64)
            * (crate::rendering::pipeline_compute::TOTAL_THREADS as u64);
        let pixels = (self.model.width * self.model.height).max(1) as u64;
        let max_density = 1.0 + (self.total_iterations / pixels) as f32;

        wgpu.queue.write_buffer(&self.compute_pipeline.parameters_buffer, 0 as BufferAddress, bytemuck::cast_slice(&[ParametersStruct {
            // fresh seed every dispatch: each batch samples a different
            // stream family, so per-stream structure averages out instead of
            // re-accumulating, and camera-move resets never replay identical
            // trajectories (dispatch_cnt restarts at 0 on every reset)
            seed: rand::random::<u32>(),
            width: self.model.width,
            height: self.model.height,
            dispatch_cnt: self.dispatch_count,
            // first dispatch after a model change: the kernel re-seeds every
            // point state instead of continuing from stale positions
            reset_points_state: (self.dispatch_count == 0) as i32,
            invocation_iters: self.invocation_iters,
            max_density,
            padding_2: 0,
        }]));

        self.dispatch_count += 1;

        let compute_cmd = self.compute_pipeline.encode_commands(wgpu);
        let render_cmd = self.render_pipeline.encode_commands(wgpu);

        let started = std::time::Instant::now();
        wgpu.queue.submit([compute_cmd, render_cmd]);
        // Block until the GPU has actually finished this batch before queueing
        // the next one. This is the backpressure the old on_submitted_work_done
        // callback was meant to provide -- that callback never fired because
        // nothing on this thread ever polled the device. PollType::Wait IS the
        // missing poll.
        let _ = wgpu.device.poll(PollType::wait_indefinitely());

        // Adaptive workload (ported from IFSRenderer): grow the per-dispatch
        // iteration count while under the frame budget, shrink hard when over,
        // so dispatches converge to one frame's worth of GPU time. Interacting
        // (frequent resets) keeps batches small and the image responsive; idle
        // rendering ramps up to orders of magnitude more throughput.
        const FRAME_BUDGET: Duration = Duration::from_millis(15);
        let elapsed = started.elapsed();
        let adjustment = if elapsed > FRAME_BUDGET { 0.66 } else { 1.1 };
        self.invocation_iters =
            ((self.invocation_iters as f64 * adjustment) as i32).clamp(50, 20_000);

        // Cap the batch rate: fast dispatches sleep off the remainder of the
        // budget so the UI thread's own frames never contend with a tight
        // resubmit loop. Slow dispatches skip the sleep entirely, so this can
        // never fall behind the GPU like the old fixed sleep did.
        if let Some(remaining) = FRAME_BUDGET.checked_sub(elapsed) {
            std::thread::sleep(remaining);
        }
    }

    fn update_model(&mut self, wgpu: &RenderState, model: &mut IFS) {
        let size_changed = model.width != self.model.width || model.height != self.model.height;

        // Only pay for shader + pipeline rebuilds when the generated WGSL
        // actually changed (transform code or params baked into the source).
        let (src, iterators) = Self::generate_shader_source(model);
        let src_changed = src != self.shader_src;

        // Display-only edits (brightness/gamma/vibrancy/bg color) must NOT
        // restart accumulation -- the tonemap reads them live. Accumulation is
        // only invalid when something that affects plotted points changed.
        let accum_invalidated = size_changed
            || src_changed
            || model.camera != self.model.camera
            || model.entropy != self.model.entropy
            || model.fuse != self.model.fuse;

        if size_changed {
            // new accumulation buffer sized for the new image (created zeroed)
            self.compute_pipeline.histogram_buffer = Self::create_histogram_buffer(wgpu, model);
            self.compute_pipeline.update_bind_group(wgpu);
            self.render_pipeline.bind_group = self.compute_pipeline.bind_group.clone();

            // resize the output texture, swapping it into the UI's existing
            // egui texture id -- the old texture drops instead of leaking
            self.render_pipeline.resize(wgpu, (model.width, model.height));
            wgpu.renderer.write().update_egui_texture_from_wgpu_texture(
                &wgpu.device,
                &self.render_pipeline.texture_view,
                FilterMode::Nearest,
                self.texture_id,
            );
        } else if accum_invalidated {
            // same size: zero the accumulated histogram on the GPU instead of
            // uploading width*height*16 bytes of zeroes from the CPU
            let mut encoder = wgpu.device.create_command_encoder(&CommandEncoderDescriptor {
                label: Some("Histogram clear"),
            });
            encoder.clear_buffer(&self.compute_pipeline.histogram_buffer, 0, None);
            wgpu.queue.submit([encoder.finish()]);
        }

        if src_changed {
            println!("transform source changed, rebuilding pipelines");
            self.shader = wgpu.device.create_shader_module(ShaderModuleDescriptor {
                label: None,
                source: ShaderSource::Wgsl(Cow::Owned(src.clone())),
            });
            self.shader_src = src;
            self.compute_pipeline.recreate_pipeline_with_shader(wgpu, &self.shader);
            self.render_pipeline.recreate_pipeline_with_shader(wgpu, &self.shader);
        }
        wgpu.queue.write_buffer(&self.compute_pipeline.iterators_buffer, 0 as BufferAddress, &bytemuck::cast_slice(&iterators));

        self.update_settings(wgpu, model);

        // update palette
        let mut colors = vec![];
        for i in 0..MAX_PALETTE_COLORS {
            let c = 1.0 - 1.0/MAX_PALETTE_COLORS as f32;
            colors.push([c, c, c, 1.0]);
        }
        wgpu.queue.write_buffer(&self.compute_pipeline.palette_buffer, 0 as BufferAddress, &bytemuck::cast_slice(&colors));

        if accum_invalidated {
            // restart accumulation; dispatch 0 sets reset_points_state so the
            // kernel re-seeds every point state
            self.dispatch_count = 0;
            self.total_iterations = 0;
        }
    }

    fn create_histogram_buffer(wgpu: &RenderState, model: &IFS) -> Buffer {
        wgpu.device.create_buffer(&BufferDescriptor {
            label: Some("Histogram buffer"),
            size: ((model.width * model.height) as usize * size_of::<[f32; 4]>()) as BufferAddress,
            // COPY_DST so clear_buffer can zero it in place on later resets
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    /// DEBUG: read the histogram back and print it as ASCII density art, to
    /// tell apart "accumulation is wrong" from "display is wrong".
    fn debug_dump_histogram(&self, wgpu: &RenderState) {
        let (w, h) = (self.model.width as usize, self.model.height as usize);
        let size = (w * h * size_of::<[f32; 4]>()) as BufferAddress;
        let staging = wgpu.device.create_buffer(&BufferDescriptor {
            label: Some("Histogram readback"),
            size,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = wgpu.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
        encoder.copy_buffer_to_buffer(&self.compute_pipeline.histogram_buffer, 0, &staging, 0, size);
        wgpu.queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        slice.map_async(MapMode::Read, |_| {});
        let _ = wgpu.device.poll(PollType::wait_indefinitely());
        let data = slice.get_mapped_range();
        let px: &[[f32; 4]] = bytemuck::cast_slice(&data);

        println!("hist[0] sentinel = {:?}", px[0]);

        let (gw, gh) = (64usize, 24usize);
        let mut grid = vec![0f32; gw * gh];
        let mut max_a = 0f32;
        let mut nonzero = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = px[x + y * w][3];
                if a > 0.0 {
                    nonzero += 1;
                    max_a = max_a.max(a);
                    grid[(x * gw / w) + (y * gh / h) * gw] += a;
                }
            }
        }
        let gmax = grid.iter().cloned().fold(0f32, f32::max).max(1e-9);
        println!("== histogram {}x{}: {} nonzero px, max alpha {:.4} ==", w, h, nonzero, max_a);
        let ramp = [' ', '.', ':', '*', '#', '@'];
        for gy in 0..gh {
            let row: String = (0..gw).map(|gx| {
                let v = grid[gx + gy * gw] / gmax;
                ramp[((v * 5.0).ceil() as usize).min(5)]
            }).collect();
            println!("|{row}|");
        }
        drop(data);

        // point states: pos(vec4) + color_index + dummy0 + iterator_index + iteration_depth
        let ssize = (P_STATE_SIZE * TOTAL_THREADS) as BufferAddress;
        let sstaging = wgpu.device.create_buffer(&BufferDescriptor {
            label: Some("State readback"),
            size: ssize,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = wgpu.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
        encoder.copy_buffer_to_buffer(&self.compute_pipeline.state_buffer, 0, &sstaging, 0, ssize);
        wgpu.queue.submit([encoder.finish()]);
        let sslice = sstaging.slice(..);
        sslice.map_async(MapMode::Read, |_| {});
        let _ = wgpu.device.poll(PollType::wait_indefinitely());
        let sdata = sslice.get_mapped_range();
        let states: &[[f32; 8]] = bytemuck::cast_slice(&sdata);
        let mut invalid = 0usize;
        let mut zero_pos = 0usize;
        for s in states {
            if s[7].to_bits() as i32 == -1 || f32::from_bits(s[7].to_bits()) < 0.0 { }
            let depth = i32::from_ne_bytes(s[7].to_ne_bytes());
            if depth == -1 { invalid += 1; }
            if s[0] == 0.0 && s[1] == 0.0 && s[2] == 0.0 { zero_pos += 1; }
        }
        println!("== {} states: {} depth==-1, {} at origin ==", states.len(), invalid, zero_pos);
        for s in states.iter().take(6) {
            let idx = i32::from_ne_bytes(s[6].to_ne_bytes());
            let depth = i32::from_ne_bytes(s[7].to_ne_bytes());
            println!("  pos=({:9.4},{:9.4},{:9.4}) color={:6.3} iter_idx={} depth={}",
                     s[0], s[1], s[2], s[4], idx, depth);
        }
    }

    /// DEBUG: print density profiles through the image to characterize the
    /// striping -- per-row and per-column alpha sums over the full width/height.
    fn debug_dump_profiles(&self, wgpu: &RenderState) {
        let (w, h) = (self.model.width as usize, self.model.height as usize);
        let size = (w * h * size_of::<[f32; 4]>()) as BufferAddress;
        let staging = wgpu.device.create_buffer(&BufferDescriptor {
            label: Some("Histogram readback"),
            size,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = wgpu.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
        encoder.copy_buffer_to_buffer(&self.compute_pipeline.histogram_buffer, 0, &staging, 0, size);
        wgpu.queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        slice.map_async(MapMode::Read, |_| {});
        let _ = wgpu.device.poll(PollType::wait_indefinitely());
        let data = slice.get_mapped_range();
        let raw: &[[u32; 4]] = bytemuck::cast_slice(&data);
        let px: Vec<[f32; 4]> = raw.iter().map(|c| c.map(|v| v as f32 / 256.0)).collect();

        let row_sum: Vec<f32> = (0..h)
            .map(|y| (0..w).map(|x| px[x + y * w][3]).sum())
            .collect();
        let col_sum: Vec<f32> = (0..w)
            .map(|x| (0..h).map(|y| px[x + y * w][3]).sum())
            .collect();

        // find the densest band and print consecutive values there
        let peak_y = row_sum.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0);
        let peak_x = col_sum.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0);
        println!("== dispatch {}: row profile around y={} ==", self.dispatch_count, peak_y);
        for y in peak_y.saturating_sub(20)..(peak_y + 20).min(h) {
            println!("  row {y:4}: {:12.1}", row_sum[y]);
        }
        println!("== col profile around x={} ==", peak_x);
        for x in peak_x.saturating_sub(20)..(peak_x + 20).min(w) {
            println!("  col {x:4}: {:12.1}", col_sum[x]);
        }
    }


    pub fn create_iterator_struct(i: &crate::model::iterator::Iterator, id: i32) -> IteratorStruct {
        IteratorStruct {
            color_speed: 0.0,
            color_index: 0.0,
            opacity: 0.0,
            reset_prob: 0.0,
            reset_alias: 0,
            tf_id: id,
            real_params_index: 0,
            vec3_params_index: 0,
            shading_mode: 0,
            tf_mix: 0.0,
            tf_add: 0.0,
            padding2: 0,
        }
    }
    /// Splice the model's transform snippets into the kernel source and build
    /// the matching IteratorStruct array. Pure -- compiles nothing, so callers
    /// can compare the result against the currently-loaded source and skip
    /// the (expensive) shader/pipeline rebuild when nothing changed.
    fn generate_shader_source(model: &IFS) -> (String, Vec<IteratorStruct>) {
        let mut src_string = String::new();
        let mut iterators: Vec<IteratorStruct> = vec![];

        for (n, it) in model.iterators.iter().enumerate() {
            let mut real_vars = String::new();
            for (name, val) in &it.real_params {
                real_vars.push_str(&format!("\nvar {name} = {val};"))
            }

            let mut vec3_vars = String::new();
            for (name, val) in &it.vec3_params {
                vec3_vars.push_str(&format!("\nvar {name} = vec3({}, {}, {});", val[0], val[1], val[2]))
            }

            src_string.push_str(&format!("
                if (iter.tf_id == {n}) {{
                    {real_vars}
                    {vec3_vars}
                    {}
                }}", it.transform.source_code)
            );

            // Todo: never, lol
            iterators.push(IteratorStruct {
                color_speed: it.color_speed,
                color_index: it.color_index,
                opacity: it.opacity,
                reset_prob: 0.0,
                reset_alias: 0,
                tf_id: n as i32,
                real_params_index: 0, //MAKE ME REAAAAAAAAAL
                vec3_params_index: 0, // VEC ME DADDY
                shading_mode: 0,
                tf_mix: it.mix,
                tf_add: it.add,
                padding2: 0,
            });
        }

        // Read from disk in dev so the kernel can be hot-edited without
        // recompiling, but fall back to the compiled-in copy so the binary
        // works no matter what directory it is launched from.
        let src = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/rendering/ifs_kernel.wgsl"))
            .unwrap_or_else(|_| include_str!("ifs_kernel.wgsl").to_owned());

        (src.replace("@transforms", &src_string), iterators)
    }
    fn update_settings(&self, wgpu: &RenderState, model: &mut IFS) {
        let settings = SettingsStruct {
            camera_params: model.camera.create_camera_struct(),
            fog_effect: 0.0,
            itnum: model.iterators.len() as u32,
            palettecnt: MAX_PALETTE_COLORS as i32,
            mark_area_in_focus: 0,
            warmup: model.fuse,
            entropy: model.entropy as f32,
            max_filter_radius: 0,
            padding0: 0,
            filter_method: 0,
            filter_param0: 0.0,
            filter_param1: 0.0,
            filter_param2: 0.0,
            brightness: model.brightness as f32,
            inv_gamma: model.gamma_inv as f32,
            gamma_threshold: model.gamma_thresh as f32,
            vibrancy: model.vibrancy as f32,
            bg_color: [
                model.background_color[0],
                model.background_color[1],
                model.background_color[2],
                1.0,
            ],
        };

        wgpu.queue.write_buffer(
            &self.compute_pipeline.settings_buffer,
            0 as BufferAddress,
            bytemuck::bytes_of(&settings)
        );

    }
}
