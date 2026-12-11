//! The device: made on the work pool, with logi's kernels compiled once; every run is one submit, waited for, and read
//! back. Whatever wgpu reports while a run is under way (a lost device, an uncaptured error, a timeout, a panic out
//! of `poll`) is a fault: the caller turns the GPU off.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wgpu::PollType;
use wgpu::util::DeviceExt;

/// The longest a run may take before the device counts as lost.
const WAIT: Duration = Duration::from_secs(10);

/// One kernel's parameters (`Params` in `kernels.wgsl`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Params {
    pub w_in: u32,
    pub h_in: u32,
    pub w_out: u32,
    pub h_out: u32,
    pub off: i32,
    pub r: u32,
    pub inv: u32,
    pub ox: i32,
    pub oy: i32,
    pub count: u32,
}

impl Params {
    /// The uniform's words, in the shader's order (two words of padding to 48 bytes).
    fn words(&self) -> [u32; 12] {
        [
            self.w_in,
            self.h_in,
            self.w_out,
            self.h_out,
            self.off.cast_unsigned(),
            self.r,
            self.inv,
            self.ox.cast_unsigned(),
            self.oy.cast_unsigned(),
            self.count,
            0,
            0,
        ]
    }
}

/// A quad as the `quad` kernel reads it.
#[derive(Clone, Copy, Default)]
pub(crate) struct QuadIn {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub radius: f32,
    pub fill: u32,
}

impl QuadIn {
    /// The quad's words, in the shader's order (two words of padding to 32 bytes).
    fn words(&self) -> [u32; 8] {
        [
            self.x.cast_unsigned(),
            self.y.cast_unsigned(),
            self.w.cast_unsigned(),
            self.h.cast_unsigned(),
            self.radius.to_bits(),
            self.fill,
            0,
            0,
        ]
    }
}

/// The kernels.
#[derive(Clone, Copy)]
pub(crate) enum Kernel {
    Down,
    BoxX,
    BoxY,
    Sample,
    Quad,
}

/// A buffer of words on the device.
pub(crate) struct Words {
    buf: wgpu::Buffer,
    len: usize,
}

/// One dispatch: a kernel over `params.w_out` x `params.h_out`, from `src` into `dst`.
pub(crate) struct Step<'a> {
    pub kernel: Kernel,
    pub params: Params,
    pub src: &'a Words,
    pub dst: &'a Words,
    pub quads: Option<&'a wgpu::Buffer>,
}

pub(crate) struct Dev {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    pipelines: [wgpu::ComputePipeline; 5],
    /// Bound where a kernel reads nothing.
    dummy: wgpu::Buffer,
    fault: Arc<Mutex<Option<String>>>,
}

/// BUFFER bound whole at BINDING.
fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

/// Keeps the first fault.
fn record(fault: &Mutex<Option<String>>, value: String) {
    let mut slot = saman::lock(fault);
    if slot.is_none() {
        *slot = Some(value);
    }
}

/// The adapter a transient path wants: an integrated GPU first (`PowerPreference::LowPower`), then a discrete one,
/// then any other (a software one, as lavapipe in the check image).
fn adapter(instance: &wgpu::Instance) -> Option<wgpu::Adapter> {
    let rank = |a: &wgpu::Adapter| match a.get_info().device_type {
        wgpu::DeviceType::IntegratedGpu => 0,
        wgpu::DeviceType::DiscreteGpu => 1,
        _ => 2,
    };
    pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN | wgpu::Backends::METAL))
        .into_iter()
        .min_by_key(rank)
}

impl Dev {
    /// Make the device and compile the kernels: a blocking call, for the work pool.
    pub(crate) fn make() -> Result<Dev, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter =
            adapter(&instance).ok_or("no GPU adapter (Vulkan or Metal) on this machine")?;
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("logi"),
            required_limits: adapter.limits(),
            ..Default::default()
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).map_err(|e| e.to_string())?;
        let fault = Arc::new(Mutex::new(None));
        let sink = fault.clone();
        device.set_device_lost_callback(move |reason, message| {
            record(&sink, format!("{reason:?}: {message}"))
        });
        let sink = fault.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| record(&sink, e.to_string())));

        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let store = |read_only| buffer(wgpu::BufferBindingType::Storage { read_only });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(0, buffer(wgpu::BufferBindingType::Uniform)),
                entry(1, store(true)),
                entry(2, store(false)),
                entry(3, store(true)),
            ],
        });
        let pipelines = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("logi"),
            source: wgpu::ShaderSource::Wgsl(include_str!("kernels.wgsl").into()),
        });
        let pipeline = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&pipelines),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let pipelines = ["down", "box_x", "box_y", "sample", "quad"].map(pipeline);
        let dummy = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 32,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let dev = Dev {
            device,
            queue,
            layout,
            pipelines,
            dummy,
            fault,
        };
        dev.check()?;
        Ok(dev)
    }

    /// The first fault, if any.
    pub(crate) fn check(&self) -> Result<(), String> {
        match &*saman::lock(&self.fault) {
            Some(m) => Err(m.clone()),
            None => Ok(()),
        }
    }

    /// Destroy the device, as a driver reset would.
    pub(crate) fn destroy(&self) {
        self.device.destroy();
    }

    /// A buffer of LEN words, filled from DATA when given.
    pub(crate) fn words(&self, len: usize, data: Option<&[u32]>) -> Words {
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        // a zero-sized binding is invalid: one word at least
        let size = (len.max(1) * 4) as u64;
        let buf = match data {
            Some(d) => self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::cast_slice(d),
                    usage,
                }),
            None => self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            }),
        };
        Words { buf, len }
    }

    /// The quads, for the `quad` kernel.
    pub(crate) fn quads(&self, q: &[QuadIn]) -> wgpu::Buffer {
        let one = [QuadIn::default()];
        let q = if q.is_empty() { &one[..] } else { q };
        let words: Vec<u32> = q.iter().flat_map(QuadIn::words).collect();
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&words),
                usage: wgpu::BufferUsages::STORAGE,
            })
    }

    /// Run STEPS in order, in one submit, and read OUT back into WORDS.
    pub(crate) fn run(&self, steps: &[Step], out: &Words, words: &mut [u32]) -> Result<(), String> {
        self.check()?;
        let groups: Vec<(wgpu::BindGroup, &Step)> = steps
            .iter()
            .map(|s| {
                let params = self
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: None,
                        contents: bytemuck::cast_slice(&s.params.words()),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
                let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.layout,
                    entries: &[
                        entry(0, &params),
                        entry(1, &s.src.buf),
                        entry(2, &s.dst.buf),
                        entry(3, s.quads.unwrap_or(&self.dummy)),
                    ],
                });
                (group, s)
            })
            .collect();
        let bytes = (out.len.max(1) * 4) as u64;
        let stage = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            for (group, s) in &groups {
                pass.set_pipeline(&self.pipelines[s.kernel as usize]);
                pass.set_bind_group(0, group, &[]);
                pass.dispatch_workgroups(s.params.w_out.div_ceil(8), s.params.h_out.div_ceil(8), 1);
            }
        }
        encoder.copy_buffer_to_buffer(&out.buf, 0, &stage, 0, bytes);
        let index = self.queue.submit([encoder.finish()]);
        self.wait(Some(index))?;
        let slice = stage.slice(..bytes);
        let (sent, got) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            saman::delivered(sent.send(r), "the read-back's receiver");
        });
        self.wait(None)?;
        match got.try_recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => return Err("the read-back never finished".into()),
        }
        {
            let view = slice.get_mapped_range().map_err(|e| e.to_string())?;
            let read: &[u32] = bytemuck::cast_slice(view.as_ref());
            words.copy_from_slice(&read[..words.len()]);
        }
        stage.unmap();
        self.check()
    }

    fn wait(&self, submission_index: Option<wgpu::SubmissionIndex>) -> Result<(), String> {
        let poll = catch_unwind(AssertUnwindSafe(|| {
            self.device.poll(PollType::Wait {
                submission_index,
                timeout: Some(WAIT),
            })
        }));
        match poll {
            Ok(Ok(_)) => self.check(),
            Ok(Err(wgpu::PollError::Timeout)) => Err(format!(
                "gave up waiting {WAIT:?} for the device: it may still be working"
            )),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("the driver lost the device".into()),
        }
    }
}
