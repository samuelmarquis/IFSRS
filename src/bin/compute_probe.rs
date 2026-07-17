//! Minimal compute-dispatch probe, bisecting the silent no-op compute pass.
//! Run: cargo run --bin compute_probe

use futures::executor::block_on;
use wgpu::util::DeviceExt;
use wgpu::*;

fn main() {
    env_logger::init();
    let instance = Instance::default();
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        .expect("no adapter");
    println!("adapter: {:?} ({:?})", adapter.get_info().name, adapter.get_info().backend);
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("no device");
    device.on_uncaptured_error(std::sync::Arc::new(|e| eprintln!("WGPU ERROR: {e}")));

    // --- probe 1: trivial shader, trivial layout ---
    let trivial_src = r#"
        @group(0) @binding(0) var<storage, read_write> out: array<u32>;
        @compute @workgroup_size(64)
        fn main(@builtin(global_invocation_id) id: vec3<u32>) {
            out[id.x] = id.x + 1000u;
        }
    "#;
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("trivial"),
        source: ShaderSource::Wgsl(trivial_src.into()),
    });
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("out"),
        size: 256 * 4,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
    });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: Some(&pl),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor { label: None, timestamp_writes: None });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, Some(&bg), &[]);
        pass.dispatch_workgroups(4, 1, 1);
    }
    let staging = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 256 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_buffer_to_buffer(&buf, 0, &staging, 0, 256 * 4);
    queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    slice.map_async(MapMode::Read, |_| {});
    let _ = device.poll(PollType::wait_indefinitely());
    let data = slice.get_mapped_range();
    let words: &[u32] = bytemuck::cast_slice(&data);
    println!("probe 1 (trivial): out[0..4] = {:?}  (expect [1000,1001,1002,1003])", &words[0..4]);
    drop(data);
    staging.unmap();

    // --- probe 2: the real IFS kernel through the real Compute setup ---
    // (identical layout construction path as the app)
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/rendering/ifs_kernel.wgsl"))
        .expect("kernel source");
    let src = src.replace("@transforms", "\nif (iter.tf_id == 0) { return vec3(0.5 - random(), 0.5 - random(), 0.5 - random()); }");
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("ifs_kernel"),
        source: ShaderSource::Wgsl(src.clone().into()),
    });
    println!("kernel module created");

    // reuse the app's own pipeline construction by mimicking Compute::init sizes
    let mk_storage = |size: u64| device.create_buffer(&BufferDescriptor {
        label: None, size, usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC, mapped_at_creation: false,
    });
    let mk_uniform = |size: u64| device.create_buffer(&BufferDescriptor {
        label: None, size, usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let histogram = mk_storage(512 * 512 * 16);
    let state = mk_storage(32 * 16384);
    let settings = mk_uniform(192);
    let iterators = mk_uniform(48 * 100);
    let alias = mk_uniform(16 * 100);
    let palette = mk_uniform(16 * 256);
    let realp = mk_uniform(16 * 200);
    let vec3p = mk_uniform(16 * 200);
    let params = mk_uniform(32);
    let next_sample = mk_storage(4);

    // EXACTLY the app's visibility flags: storage bindings are COMPUTE|FRAGMENT,
    // uniforms are ShaderStages::all()
    let entries: Vec<BindGroupLayoutEntry> = (0..10).map(|i| BindGroupLayoutEntry {
        binding: i,
        visibility: if i == 0 || i == 1 || i == 9 {
            ShaderStages::COMPUTE | ShaderStages::FRAGMENT
        } else {
            ShaderStages::all()
        },
        ty: BindingType::Buffer {
            ty: if i == 0 || i == 1 || i == 9 {
                BufferBindingType::Storage { read_only: false }
            } else {
                BufferBindingType::Uniform
            },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }).collect();
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &entries });
    let bufs = [&histogram, &state, &settings, &iterators, &alias, &palette, &realp, &vec3p, &params, &next_sample];
    let bge: Vec<BindGroupEntry> = bufs.iter().enumerate().map(|(i, b)| BindGroupEntry {
        binding: i as u32,
        resource: b.as_entire_binding(),
    }).collect();
    let bg = device.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl, entries: &bge });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: Some("ifs"),
        layout: Some(&pl),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    println!("kernel pipeline created");

    // parameters: seed, width, height, dispatch_cnt, reset=1, iters=8, pad, pad
    let p: [u32; 8] = [699912576, 512, 512, 0, 1, 8, 0, 0];
    queue.write_buffer(&params, 0, bytemuck::cast_slice(&p));
    // settings: leave zeroed except itnum=1, warmup=0 (offsets: camera 128B, fog 128, itnum 132)
    queue.write_buffer(&settings, 132, bytemuck::cast_slice(&[1u32]));

    let run = |pipeline: &ComputePipeline, tag: &str| {
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
        encoder.clear_buffer(&histogram, 0, None);
        encoder.clear_buffer(&state, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor { label: None, timestamp_writes: None });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, Some(&bg), &[]);
            pass.dispatch_workgroups(256, 1, 1);
        }
        let staging_h = device.create_buffer(&BufferDescriptor {
            label: None, size: 64, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        let staging_s = device.create_buffer(&BufferDescriptor {
            label: None, size: 128, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&histogram, 0, &staging_h, 0, 64);
        encoder.copy_buffer_to_buffer(&state, 0, &staging_s, 0, 128);
        queue.submit([encoder.finish()]);
        let sh = staging_h.slice(..);
        sh.map_async(MapMode::Read, |_| {});
        let ss = staging_s.slice(..);
        ss.map_async(MapMode::Read, |_| {});
        let _ = device.poll(PollType::wait_indefinitely());
        let dh = sh.get_mapped_range();
        let fh: &[f32] = bytemuck::cast_slice(&dh);
        let ds = ss.get_mapped_range();
        let fs_: &[f32] = bytemuck::cast_slice(&ds);
        println!("[{tag}] hist[0]={:?} state[0]={:?}", &fh[0..4], &fs_[0..4]);
    };

    run(&pipeline, "full-kernel");

    // --- bisection variants: same helpers, replacement main() bodies ---
    let helpers = src.split("@compute").next().unwrap().to_owned();
    let variants: Vec<(&str, &str)> = vec![
        ("A sentinel-only", "histogram[0] = vec4(9.9); state[gid].pos = vec4(1.0);"),
        ("B +rng+reset", "seed_rng(gid); var p = reset_state(); state[gid] = p; histogram[0] = vec4(9.9);"),
        ("C +loop+transform", "seed_rng(gid);
            var p = reset_state();
            for (var i = 0; i < parameters.invocation_iters; i++) {
                let r = random();
                var r_index = alias_sample_xaos(u32(p.iterator_index), r);
                if (r_index == -1 || p.iteration_depth == -1 || random() < settings.entropy) { p = reset_state(); }
                else { p.iterator_index = r_index; }
                let it = iterators[p.iterator_index];
                let ret = apply_transform(it, p);
                p.pos = vec4(ret, 0.0);
            }
            state[gid] = p; histogram[0] = vec4(9.9);"),
        ("D +coloring", "seed_rng(gid);
            var p = reset_state();
            for (var i = 0; i < parameters.invocation_iters; i++) {
                let it = iterators[p.iterator_index];
                let p0 = p.pos;
                let ret = apply_transform(it, p);
                p.pos = vec4(ret, 0.0);
                apply_coloring(it, p0, p.pos, p.color_index);
                p.iteration_depth++;
            }
            state[gid] = p; histogram[0] = vec4(9.9);"),
        ("E +project", "seed_rng(gid);
            var p = reset_state();
            for (var i = 0; i < parameters.invocation_iters; i++) {
                let it = iterators[p.iterator_index];
                let ret = apply_transform(it, p);
                p.pos = vec4(ret, 0.0);
                let projf = project(settings.camera, p.pos.xyz);
                if (projf.x == -2.0) { continue; }
                let proj = vec2<i32>(i32(round(projf.x)), i32(round(projf.y)));
                accumulate_hit(proj, vec4(0.1));
            }
            state[gid] = p; histogram[0] = vec4(9.9);"),
    ];
    for (tag, body) in variants {
        let vsrc = format!("{helpers}\n@compute @workgroup_size(64)\nfn main(@builtin(global_invocation_id) id: vec3<u32>) {{\n let gid = id.x;\n {body}\n}}\n");
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some(tag),
            source: ShaderSource::Wgsl(vsrc.into()),
        });
        let vpipe = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some(tag),
            layout: Some(&pl),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        run(&vpipe, tag);
    }

    // --- module-text bisection: which part of the prelude kills execution ---
    let i_bind = src.find("@group(0) @binding(0)").expect("bind marker");
    let i_funcs = src[..src.find("@compute").unwrap()].find("\nfn ").expect("fn marker");
    let i_proj = src.find("fn project_perspective").expect("proj marker");
    let s_head = &src[..i_bind];             // consts + structs
    let s_bind = &src[i_bind..i_funcs];      // @group declarations
    let s_funcs1 = &src[i_funcs..i_proj];    // hash/rng helpers
    let s_funcs2 = &src[i_proj..src.find("@compute").unwrap()]; // projection/alias/reset/coloring/transform

    let trivial_main = "@compute @workgroup_size(64)\nfn main(@builtin(global_invocation_id) id: vec3<u32>) {\n let gid = id.x;\n histogram[0] = vec4(9.9); state[gid].pos = vec4(1.0);\n}\n";

    // --- layout bisection: same minimal shader, different layouts ---
    let m1_text = format!("struct P_State {{ pos: vec4<f32>, color_index: f32, dummy0: f32, iterator_index: i32, iteration_depth: i32, }}\n@group(0) @binding(0) var<storage, read_write> histogram: array<vec4<f32>>;\n@group(0) @binding(1) var<storage, read_write> state: array<P_State>;\n{trivial_main}");
    let m1_module = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("m1"),
        source: ShaderSource::Wgsl(m1_text.clone().into()),
    });
    let mk_layout = |n: u32, storage_vis: ShaderStages, uniform_vis: ShaderStages| {
        let entries: Vec<BindGroupLayoutEntry> = (0..n).map(|i| BindGroupLayoutEntry {
            binding: i,
            visibility: if i == 0 || i == 1 || i == 9 { storage_vis } else { uniform_vis },
            ty: BindingType::Buffer {
                ty: if i == 0 || i == 1 || i == 9 {
                    BufferBindingType::Storage { read_only: false }
                } else {
                    BufferBindingType::Uniform
                },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }).collect();
        device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &entries })
    };
    let layout_variants = [
        ("L1 2-entry COMPUTE", 2u32, ShaderStages::COMPUTE, ShaderStages::COMPUTE),
        ("L2 2-entry C|F", 2, ShaderStages::COMPUTE.union(ShaderStages::FRAGMENT), ShaderStages::COMPUTE),
        ("L3 10-entry COMPUTE", 10, ShaderStages::COMPUTE, ShaderStages::COMPUTE),
        ("L4 10-entry app-vis", 10, ShaderStages::COMPUTE.union(ShaderStages::FRAGMENT), ShaderStages::all()),
    ];
    for (tag, n, sv, uv) in layout_variants {
        let bgl_v = mk_layout(n, sv, uv);
        let bge_v: Vec<BindGroupEntry> = bufs.iter().take(n as usize).enumerate().map(|(i, b)| BindGroupEntry {
            binding: i as u32,
            resource: b.as_entire_binding(),
        }).collect();
        let bg_v = device.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl_v, entries: &bge_v });
        let pl_v = device.create_pipeline_layout(&PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl_v)], immediate_size: 0 });
        let pipe_v = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some(tag), layout: Some(&pl_v), module: &m1_module,
            entry_point: Some("main"), compilation_options: Default::default(), cache: None,
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
        encoder.clear_buffer(&histogram, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor { label: None, timestamp_writes: None });
            pass.set_pipeline(&pipe_v);
            pass.set_bind_group(0, Some(&bg_v), &[]);
            pass.dispatch_workgroups(256, 1, 1);
        }
        let staging = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&histogram, 0, &staging, 0, 16);
        queue.submit([encoder.finish()]);
        let sl = staging.slice(..);
        sl.map_async(MapMode::Read, |_| {});
        let _ = device.poll(PollType::wait_indefinitely());
        let d = sl.get_mapped_range();
        let f: &[f32] = bytemuck::cast_slice(&d);
        println!("[{tag}] hist[0]={:?}", &f[0..4]);
    }
    let m1 = format!("struct P_State {{ pos: vec4<f32>, color_index: f32, dummy0: f32, iterator_index: i32, iteration_depth: i32, }}\n@group(0) @binding(0) var<storage, read_write> histogram: array<vec4<f32>>;\n@group(0) @binding(1) var<storage, read_write> state: array<P_State>;\n{trivial_main}");
    let m3 = format!("{s_head}{s_bind}\n{trivial_main}");
    let m4 = format!("{s_head}{s_bind}{s_funcs1}\n{trivial_main}");
    let m5 = format!("{s_head}{s_bind}{s_funcs1}{s_funcs2}\n{trivial_main}");
    for (tag, text) in [("M1 min-decls", m1), ("M3 all-decls", m3), ("M4 +hash-fns", m4), ("M5 +all-fns", m5)] {
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some(tag),
            source: ShaderSource::Wgsl(text.into()),
        });
        let vpipe = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some(tag),
            layout: Some(&pl),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        run(&vpipe, tag);
    }
}
