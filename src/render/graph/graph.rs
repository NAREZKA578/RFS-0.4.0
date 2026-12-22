//! Render Graph
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The RenderGraph manages the execution order of render passes
//! and their dependencies on resources (textures, buffers).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::{GraphResource, RenderPassNode, ResourceType, ResourceUsage};
use crate::render::core::RenderContext;
use crate::render::scene::Scene;
use crate::rhi::types::Format;
use crate::rhi::Device;

/// Render Graph that manages render passes and their dependencies
pub struct RenderGraph {
    /// All render pass nodes
    nodes: Vec<RenderPassNode>,
    /// Node index map for quick lookup
    node_indices: HashMap<String, usize>,
    /// Resource map
    resources: HashMap<String, GraphResource>,
    /// Execution order (topologically sorted)
    execution_order: Vec<usize>,
    /// How many times each node has executed, parallel to `nodes`. Bug №313.
    ///
    /// On the graph rather than on the node on purpose. Adding a field to
    /// `RenderPassNode` breaks every struct-literal construction of it across the
    /// repository — I tried that first and broke `examples/cube.rs` on the first
    /// build, which is the exact trap bug №300 describes for `GeometryPassState`.
    /// And the counter belongs to the frame anyway: "did this pass run in this
    /// graph" is a question about the graph, not about the node.
    ///
    /// Not a global, because cargo runs tests in parallel threads in one process and
    /// a process-global registry would attribute one test's passes to another.
    execution_counts: Vec<u64>,
    /// How many times each node actually contributed to a frame, parallel to
    /// `nodes`. Bug №653.
    ///
    /// `execution_counts` says the graph *reached* the pass. This says the pass
    /// *did something*. The two are different questions, and the instrument
    /// that was built to answer "was this subsystem ever really used" could
    /// only answer the first one — so five passes that dispatched every frame
    /// and recorded nothing read as "running".
    recorded_counts: Vec<u64>,
    /// Why each pass last recorded nothing, by name.
    ///
    /// The reason is the actionable part: "no pipeline" and "no framebuffer"
    /// are two different bugs, and a list of names cannot tell them apart.
    skip_reasons: HashMap<String, String>,
    /// What the last recorded frame drew. See [`FrameDraws`].
    last_frame_draws: FrameDraws,
    /// Whether the graph has been initialized.
    ///
    /// Bug: the graph could be executed before it was initialized, and then
    /// every pass did no work — no targets, no pipelines, nothing recorded —
    /// and the frame was submitted as an empty command buffer. The reason was
    /// not printed at the level a caller sees: the instrument that knows is an
    /// *info* line, and the default threshold prints warnings and not info.
    ///
    /// The flag lets the renderer initialize the graph on the first frame that
    /// needs it, so a caller who adds passes and renders does not have to
    /// remember a separate step to get anything on the screen.
    initialized: bool,
    /// Last screen extent used to create screen-sized graph resources.
    /// Bug №682: resize must update screen resources, not only notify passes.
    screen_width: u32,
    screen_height: u32,
    /// Screen-sized graph resources were dropped by resize and need recreation.
    screen_resources_dirty: bool,
    /// Dirty flag (needs re-sorting)
    dirty: bool,
    /// Reused command buffer for graph execution/recording (#813).
    ///
    /// `execute` and `record` used to allocate a fresh command pool and buffer
    /// every frame. The buffer is CPU-side command storage in this RHI, so
    /// keeping it across frames retains the command Vec capacity after reset.
    command_buffer: Option<crate::rhi::command::buffer::CommandBuffer>,
}

/// What the last recorded frame drew, counted while the commands were recorded.
///
/// Draw commands carry their vertex and index counts only while they are still
/// commands: once `submit_recorded` has taken the list the backend owns it and
/// there is nothing left to ask. So the graph counts at the one point where the
/// list is inspectable, and the renderer picks the total up with
/// [`take_last_frame_draws`](RenderGraph::take_last_frame_draws) — "picks up"
/// rather than "reads", because the number describes a single frame and leaving
/// it in place would let the next frame count the same draws twice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameDraws {
    /// `Draw` and `DrawIndexed` commands recorded.
    pub draws: u32,
    /// Indices ÷ 3, summed over instances.
    pub triangles: u32,
    /// Vertices or indices touched, summed over instances.
    pub vertices: u32,
}

/// Bug #851: shadow map resources are pass-owned (ShadowPass publishes texture/view).
/// The graph must not create, resize, or screen-size-reconcile them; it only tracks catalog entries.
fn is_pass_owned_shadow_map(name: &str) -> bool {
    name == "shadow_map" || name.starts_with("shadow_map_") || name.starts_with("shadow_cascade_")
}

/// Clear the per-frame "written" marks of resources a pass in this graph
/// produces.
///
/// The toggles (FXAA, bloom) only flip a node's `enabled`; the graph keeps the
/// same resources and dependency edges. A mark left over from the previous
/// frame would then tell a consumer that a switched-off producer still wrote
/// its image this frame. See `GraphResource::written_this_frame`.
///
/// Only declared outputs are cleared. A resource with no producing pass was
/// provided from outside (a test image, the swapchain, a pass-owned target)
/// and is available by definition: clearing it would make a consumer refuse a
/// real image merely because no node claims to write it.
fn reset_frame_availability<'a>(
    resources: &mut HashMap<String, GraphResource>,
    claimed_outputs: impl Iterator<Item = &'a str>,
) {
    let claimed: HashSet<&str> = claimed_outputs.collect();
    for (name, resource) in resources.iter_mut() {
        resource.written_this_frame = !claimed.contains(name.as_str());
    }
}

/// A pass that recorded has written every output it declares.
///
/// Only `recorded` counts: an *enabled* pass that skipped (no state, no
/// framebuffer, encoder refusal) has not written its target, and a consumer
/// falling back from it is the honest answer. Bug №852 (bloom/FXAA source
/// selection) is the consumer that asks.
fn mark_recorded_outputs(resources: &mut HashMap<String, GraphResource>, outputs: &[String]) {
    for output in outputs {
        if let Some(resource) = resources.get_mut(output) {
            resource.written_this_frame = true;
        }
    }
}

impl RenderGraph {
    /// Create a new empty render graph
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            node_indices: HashMap::new(),
            resources: HashMap::new(),
            execution_order: Vec::new(),
            execution_counts: Vec::new(),
            recorded_counts: Vec::new(),
            skip_reasons: HashMap::new(),
            last_frame_draws: FrameDraws::default(),
            initialized: false,
            screen_width: 0,
            screen_height: 0,
            screen_resources_dirty: false,
            dirty: false,
            command_buffer: None,
        }
    }

    /// Whether the graph has been initialized.
    ///
    /// A graph that was never initialized has no resources and no initialized
    /// passes, so every pass in it does no work. The renderer asks this before
    /// the first frame, so that "added passes and rendered" is enough.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Add a render pass node to the graph
    pub fn add_pass(&mut self, node: RenderPassNode) {
        let index = self.nodes.len();
        self.nodes.push(node);
        self.node_indices
            .insert(self.nodes[index].name.clone(), index);
        self.execution_counts.push(0);
        self.recorded_counts.push(0);
        self.dirty = true;
    }

    /// Add a resource to the graph
    pub fn add_resource(&mut self, name: &str, resource: GraphResource) {
        self.resources.insert(name.to_string(), resource);
    }

    /// Get a resource by name
    pub fn get_resource(&self, name: &str) -> Option<&GraphResource> {
        self.resources.get(name)
    }

    /// Get a mutable resource by name
    pub fn get_resource_mut(&mut self, name: &str) -> Option<&mut GraphResource> {
        self.resources.get_mut(name)
    }

    /// Add an explicit dependency edge between passes.
    ///
    /// Bug #851/#854: production wiring needs explicit, inspectable edges so
    /// resource producers run before consumers. Unknown pass names are ignored
    /// safely; duplicate edges are not added.
    pub fn add_dependency(
        &mut self,
        pass_name: &str,
        depends_on_pass: &str,
        resource_name: &str,
        usage: ResourceUsage,
    ) {
        let Some(&idx) = self.node_indices.get(pass_name) else {
            crate::warn!(
                "graph",
                "add_dependency: pass {:?} not found; edge {:?} -> {:?} ({:?}) ignored",
                pass_name,
                depends_on_pass,
                pass_name,
                resource_name
            );
            return;
        };
        let dep = super::node::PassDependency::new(depends_on_pass, resource_name, usage);
        let node = &mut self.nodes[idx];
        let exists = node.dependencies.iter().any(|d| {
            d.pass_name == dep.pass_name
                && d.resource_name == dep.resource_name
                && d.usage == dep.usage
        });
        if !exists {
            node.dependencies.push(dep);
            self.dirty = true;
        }
    }

    /// Initialize default graph resources and any pass nodes already added.
    ///
    /// This does not register passes. Pass registration is application-owned
    /// (see `Renderer::render_graph_mut` / app wiring); a graph with no passes
    /// stays empty after initialization.
    pub fn initialize(
        &mut self,
        device: &Arc<Device>,
        context: &RenderContext,
        _scene: &mut Scene,
    ) {
        // Bug №651: the size of a screen-sized target is the presentation
        // extent, not `context.resolution`.
        //
        // `resolution` is the window's *logical* size, and until the first
        // resize it is not even that — it starts as a hard-coded 1920×1080,
        // because `Renderer::new` takes a window handle and does not use it. The
        // physical size is the swapchain's extent, and the two disagree at any
        // scale factor other than 100%: a 1280×720 window at 125% has a
        // 1600×900 swapchain, so a target sized from `resolution` covers four
        // fifths of the screen.
        //
        // The rule lives in one place now — `RenderContext::drawable_extent` —
        // because it was written out again in every pass that needed a size,
        // and written out wrongly in most of them.
        let (width, height) = context.drawable_size();
        self.screen_width = width;
        self.screen_height = height;

        // Add default resources
        self.add_resource(
            "swapchain",
            GraphResource::new(
                "swapchain".to_string(),
                ResourceType::Texture,
                ResourceUsage::RenderTarget,
                width,
                height,
            ),
        );

        self.add_resource(
            "depth",
            GraphResource::new_texture(
                "depth".to_string(),
                width,
                height,
                Format::D32_SFLOAT,
                ResourceUsage::DepthStencil | ResourceUsage::Sampled,
            ),
        );

        // Add shadow map resource
        //
        // A shadow map is not window-sized: it covers the part of the world the
        // light can see, and its size comes from the shadow configuration. 2048
        // is the cascade resolution, and it stays as it is — the same reason
        // `shadow.rs` reads its size from the config rather than from the
        // resolution.
        self.add_resource(
            "shadow_map",
            GraphResource::new(
                "shadow_map".to_string(),
                ResourceType::Texture,
                ResourceUsage::DepthStencil | ResourceUsage::Sampled,
                2048,
                2048,
            ),
        );

        // Add post-process resources
        self.add_resource(
            "postprocess_bloom",
            GraphResource::new(
                "postprocess_bloom".to_string(),
                ResourceType::Texture,
                ResourceUsage::ColorAttachment | ResourceUsage::Sampled,
                width,
                height,
            ),
        );

        self.add_resource(
            "final",
            GraphResource::new_texture(
                "final".to_string(),
                width,
                height,
                context.presentation_format.unwrap_or(Format::RGBA8_UNORM),
                // Sampled as well as written: FXAA draws into it and the present
                // pass samples it, and a resource whose usage is exactly
                // `RenderTarget` deliberately gets no view at all.
                ResourceUsage::RenderTarget | ResourceUsage::Sampled,
            ),
        );

        // Scene composition targets (env-gated composition / offscreen pass targets).
        // Declared in catalog so passes can depend on them; created on demand by wanted logic.
        let scene_color_format = context.presentation_format.unwrap_or(Format::RGBA8_UNORM);
        self.add_resource(
            "scene_color",
            GraphResource::new_texture(
                "scene_color".to_string(),
                width,
                height,
                scene_color_format,
                ResourceUsage::ColorAttachment
                    | ResourceUsage::Sampled
                    | ResourceUsage::TransferSrc,
            ),
        );
        self.add_resource(
            "scene_depth",
            GraphResource::new_texture(
                "scene_depth".to_string(),
                width,
                height,
                Format::D32_SFLOAT,
                ResourceUsage::DepthStencil | ResourceUsage::Sampled,
            ),
        );

        // Bug №311: the passes are created here, but their `initialize` was never
        // called — not here, not anywhere. `RenderPassNode::initialize` had zero
        // call sites in the whole repository, which meant every pass's
        // `initialize` body was dead code: the textures, pipelines and framebuffers
        // it creates did not exist, so any `execute` that checked its framebuffer
        // returned early.
        //
        // It stayed invisible for the same reason the rest of this class does:
        // nothing fails when code does not run. The passes compiled, the tests were
        // green, and the five unwired ones had `execute` bodies that were empty
        // anyway.
        //
        // The device parameter was named `_device` and unused, which is the same
        // fact stated more quietly.
        // The resources the graph's passes actually ask for.
        //
        // Bug №652: the graph declared ten resources and created all of them,
        // which was wrong twice over. The objects were CPU-side descriptions
        // that no pass could bind — the passes that look resources up at
        // execute time (`transparent` asks for "depth", `water` for "depth"
        // and "lighting", `lighting` binds every view it can find) found
        // nothing, and the graph's resource map never fed a single pass. And
        // ten screen-sized textures nobody reads is a hundred megabytes of
        // video memory for a frame that does not use them.
        //
        // So the catalogue stays — it is the render layer's vocabulary, and it
        // says what a frame *can* have — and the creation follows the demand:
        // a resource is created when a pass in this frame produces it, or when
        // a pass in this frame reads it from another pass in this frame.
        //
        // The second half of the rule matters: a pass that reads a resource
        // whose producer is not in the frame is reading from the future, and
        // creating that resource would allocate a screen-sized texture for a
        // frame that has nothing to put in it.
        //
        // `PassDependency::resource_name` and `outputs` are what say this, and
        // before this they were never read by anything.
        let pass_names: std::collections::HashSet<String> =
            self.nodes.iter().map(|node| node.name.clone()).collect();

        let mut wanted: Vec<String> = Vec::new();
        for node in &self.nodes {
            for output in &node.outputs {
                if !output.is_empty() && !wanted.contains(output) {
                    wanted.push(output.clone());
                }
            }
            for dependency in &node.dependencies {
                if pass_names.contains(&dependency.pass_name)
                    && !dependency.resource_name.is_empty()
                    && !wanted.contains(&dependency.resource_name)
                {
                    wanted.push(dependency.resource_name.clone());
                }
            }
        }
        for name in wanted {
            // The swapchain is the presentation's. The geometry pass draws into
            // the image the renderer acquired, not into a texture the graph
            // made, and a second copy of it would be a full-screen target
            // nobody reads.
            if name == "swapchain" {
                continue;
            }
            // Bug #851: shadow map resources are pass-owned by ShadowPass (published texture/view).
            if is_pass_owned_shadow_map(&name) {
                continue;
            }
            if width == 0 || height == 0 {
                // No size, no texture. Creating a zero-sized one is refused by
                // the driver, and the frame has nothing to draw into anyway.
                continue;
            }
            if let Some(resource) = self.resources.get_mut(&name) {
                if resource.texture.is_none() && resource.buffer.is_none() {
                    resource.create(device);
                }
            }
        }

        if self.dirty {
            self.sort();
        }
        for index in 0..self.nodes.len() {
            let node = &mut self.nodes[index];
            node.initialize(device, context, &mut self.resources);
        }
        // Bug #682: screen-sized graph resources are created lazily by
        // ensure_screen_resources() on execute (it needs the device and the
        // demand set). Mark dirty so the first execute creates them.
        self.screen_resources_dirty = true;
        self.initialized = true;
    }

    /// Tell every pass the target changed size. Bug №311, №682.
    ///
    /// The counterpart of the fix above. `RenderPassNode::resize` also had no call
    /// sites, so a pass that allocated size-dependent resources had no way to learn
    /// about a resize and would keep rendering at the old dimensions until it was
    /// rebuilt by hand.
    ///
    /// Bug №682: screen-sized graph resources must also follow the new extent.
    /// Passes own most GPU targets, but the graph's own screen resources
    /// (depth/postprocess/final and any screen-sized texture it created on demand)
    /// would otherwise keep stale dimensions/handles after a resize.
    ///
    /// `device` is optional for graph-only tests; when provided, stale screen-sized
    /// GPU handles are released before being dropped so resize does not grow the
    /// backend teardown list (tracked-object leak).
    pub fn resize(&mut self, width: u32, height: u32, device: Option<&Arc<Device>>) {
        if width == 0 || height == 0 {
            // Bug #682: zero extent means no drawable target. Avoid dropping/recreating
            // resources with invalid dimensions; passes keep their last valid size.
            return;
        }
        let old_w = self.screen_width;
        let old_h = self.screen_height;
        if width == old_w && height == old_h && !self.screen_resources_dirty {
            for node in &mut self.nodes {
                node.resize(width, height);
            }
            return;
        }
        self.screen_width = width;
        self.screen_height = height;

        let mut dropped_any = false;
        for (name, resource) in &mut self.resources {
            if is_pass_owned_shadow_map(name) {
                continue;
            }
            let screen_sized =
                (old_w > 0 && old_h > 0 && resource.width == old_w && resource.height == old_h)
                    || (old_w == 0 && old_h == 0 && name != "swapchain")
                    || resource.name == "depth"
                    || resource.name == "postprocess_bloom"
                    || resource.name == "final"
                    || resource.name == "scene_color"
                    || resource.name == "scene_depth";
            if screen_sized {
                // Only a real size change invalidates the handles. A same-size
                // resize (WM_SIZE, a DPI echo, a second event for one size)
                // used to destroy live textures and views that passes had
                // cached, while the swapchain generation they key on did not
                // move: a use-after-free waiting for the next pass that read
                // its cache. Absent handles are (re)created on demand by
                // `ensure_screen_resources`.
                let size_changed = resource.width != width || resource.height != height;
                resource.width = width;
                resource.height = height;
                if !size_changed {
                    continue;
                }
                // Bug №289 class: release before dropping, otherwise tracked
                // objects accumulate in the backend teardown list.
                if resource.texture.is_some() || resource.view.is_some() {
                    if let Some(device) = device {
                        if let Some(view) = resource.view.take() {
                            device.release_texture_view(&view);
                        }
                        if let Some(texture) = resource.texture.take() {
                            device.release_texture(&texture);
                        }
                    } else {
                        resource.texture = None;
                        resource.view = None;
                    }
                    dropped_any = true;
                }
                if resource.buffer.is_some() {
                    if let Some(device) = device {
                        if let Some(buffer) = resource.buffer.take() {
                            device.release_buffer(&buffer);
                        }
                    } else {
                        resource.buffer = None;
                    }
                    dropped_any = true;
                }
                self.screen_resources_dirty = true;
            }
        }
        if dropped_any {
            self.screen_resources_dirty = true;
        }

        for node in &mut self.nodes {
            node.resize(width, height);
        }
    }

    /// Recreate screen-sized graph resources that were dropped by resize.
    /// Bug №682: resize has no device, so recreation is deferred to execution.
    fn ensure_screen_resources(&mut self, device: &Arc<Device>) {
        let width = self.screen_width;
        let height = self.screen_height;
        if !self.screen_resources_dirty || width == 0 || height == 0 || self.nodes.is_empty() {
            return;
        }

        let pass_names: std::collections::HashSet<String> =
            self.nodes.iter().map(|node| node.name.clone()).collect();
        let mut wanted: Vec<String> = Vec::new();
        for node in &self.nodes {
            for output in &node.outputs {
                if !output.is_empty() && !wanted.contains(output) {
                    wanted.push(output.clone());
                }
            }
            for dependency in &node.dependencies {
                if pass_names.contains(&dependency.pass_name)
                    && !dependency.resource_name.is_empty()
                    && !wanted.contains(&dependency.resource_name)
                {
                    wanted.push(dependency.resource_name.clone());
                }
            }
        }
        // Bug #682/#851/#852: always reconcile the screen-sized resources the
        // composed path actually reads. `depth` is deliberately absent: it is
        // created only when a pass demands it, and nothing in the live frame
        // samples the graph's "depth" resource. Allocating it every frame was a
        // full-screen depth image nobody read.
        for name in ["postprocess_bloom", "final"] {
            if !wanted.iter().any(|n| n == name) && self.resources.contains_key(name) {
                wanted.push(name.to_string());
            }
        }
        // scene_color/scene_depth: demand-driven (created when a pass wants them).
        // Keeping them in catalog allows env-gated composition to wire them by name.
        if wanted.iter().any(|n| n == "scene_color")
            && !wanted.iter().any(|n| n == "scene_depth")
            && self.resources.contains_key("scene_depth")
        {
            wanted.push("scene_depth".to_string());
        }

        for name in wanted {
            if name == "swapchain" || is_pass_owned_shadow_map(&name) {
                continue;
            }
            if let Some(resource) = self.resources.get_mut(&name) {
                let screen_sized = resource.resource_type == ResourceType::Texture
                    && !is_pass_owned_shadow_map(&name)
                    && (name == "depth"
                        || name == "postprocess_bloom"
                        || name == "final"
                        || name == "scene_color"
                        || name == "scene_depth"
                        || resource.width != 2048
                        || resource.height != 2048);
                if screen_sized {
                    resource.width = width;
                    resource.height = height;
                }
                if resource.texture.is_none() && resource.buffer.is_none() {
                    resource.create(device);
                }
            }
        }
        self.screen_resources_dirty = false;
    }

    /// Sort the graph topologically
    pub fn sort(&mut self) {
        if !self.dirty {
            return;
        }

        // Build adjacency list
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        let mut in_degree: Vec<usize> = vec![0; self.nodes.len()];

        let mut missing_dep_warned: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        for (i, node) in self.nodes.iter().enumerate() {
            for dep in &node.dependencies {
                if let Some(&j) = self.node_indices.get(&dep.pass_name) {
                    adj[j].push(i);
                    in_degree[i] += 1;
                } else if !dep.pass_name.is_empty()
                    && missing_dep_warned.insert((node.name.clone(), dep.pass_name.clone()))
                {
                    // Bug #851: dependency wiring relies on pass_name. A missing
                    // producer means no ordering edge and no automatic barrier;
                    // warn so wiring gaps are visible instead of silent.
                    crate::warn!(
                        "graph",
                        "pass {:?} depends on missing pass {:?} for resource {:?}; \
                         ordering/barrier not guaranteed",
                        node.name,
                        dep.pass_name,
                        dep.resource_name
                    );
                }
            }
        }

        // Topological sort using Kahn's algorithm
        let mut queue = VecDeque::new();
        for (i, &degree) in in_degree.iter().enumerate() {
            if degree == 0 {
                queue.push_back(i);
            }
        }

        self.execution_order.clear();
        while let Some(i) = queue.pop_front() {
            self.execution_order.push(i);
            for &neighbor in &adj[i] {
                in_degree[neighbor] -= 1;
                if in_degree[neighbor] == 0 {
                    queue.push_back(neighbor);
                }
            }
        }

        // Bug №653: Kahn's algorithm places every node it can and silently
        // drops the rest. A pass in a dependency cycle — or one that depends on
        // itself — never reaches in-degree zero, so it never enters the
        // execution order, and since the counters were read off that order, it
        // was invisible to the instrument built to find exactly this.
        //
        // So the cycle is reported rather than swallowed, and the nodes that
        // could not be placed are still executed, in the order they were added:
        // a pass that cannot be ordered is still a pass the caller asked for,
        // and dropping it silently is how a frame ends up empty with no
        // explanation.
        if self.execution_order.len() < self.nodes.len() {
            let unplaced: Vec<&str> = self
                .nodes
                .iter()
                .enumerate()
                .filter(|(i, _)| !self.execution_order.contains(i))
                .map(|(_, node)| node.name.as_str())
                .collect();
            crate::error!(
                "graph",
                "the pass dependencies contain a cycle, so these passes cannot be \
                 ordered: {unplaced:?}; they will run in the order they were added"
            );
            for i in 0..self.nodes.len() {
                if !self.execution_order.contains(&i) {
                    self.execution_order.push(i);
                }
            }
        }

        // The per-node field is documented as "set by the sort": fill it from
        // the order just computed, or it stays 0 for every pass forever.
        for (order, &index) in self.execution_order.iter().enumerate() {
            self.nodes[index].execution_order = order;
        }

        self.dirty = false;
    }

    /// Whether a node reads a resource an earlier pass wrote this frame.
    ///
    /// The graph gives order, not memory visibility: a pass that samples what
    /// a previous pass wrote needs an explicit dependency (Bug №851/852/854).
    /// Conservative on purpose: the barrier this gates is one memory barrier
    /// with the whole command range on both sides, which is always legal
    /// outside a render pass. Layout transitions stay the passes' business.
    fn reads_a_produced_resource(node: &RenderPassNode, produced: &HashSet<String>) -> bool {
        node.dependencies
            .iter()
            .any(|dependency| produced.contains(&dependency.resource_name))
    }

    /// Record the cross-pass memory dependency before a node, when it reads a
    /// resource an earlier pass produced.
    fn record_inter_pass_barrier(
        encoder: &mut crate::rhi::CommandEncoder,
        node: &RenderPassNode,
        produced: &HashSet<String>,
    ) {
        if !Self::reads_a_produced_resource(node, produced) {
            return;
        }
        let all = crate::rhi::types::PipelineStage::all();
        if !encoder.record(crate::rhi::command::commands::Command::PipelineBarrier(
            crate::rhi::sync::barrier::PipelineBarrier {
                src_stage: all,
                dst_stage: all,
                memory_barriers: vec![crate::rhi::sync::barrier::MemoryBarrier {
                    src_access: crate::rhi::types::AccessFlags::all(),
                    dst_access: crate::rhi::types::AccessFlags::all(),
                }],
                buffer_barriers: vec![],
                texture_barriers: vec![],
            },
        )) {
            crate::error!(
                "graph",
                "the inter-pass barrier was rejected by the encoder"
            );
        }
    }

    /// Execute the render graph
    pub fn execute(
        &mut self,
        device: &Arc<Device>,
        context: &mut RenderContext,
        scene: &mut Scene,
    ) {
        // Cleared before anything can return early: the renderer takes these
        // counts unconditionally, and a stale value from the previous frame
        // would be counted again for a frame that drew nothing.
        self.last_frame_draws = FrameDraws::default();
        if self.dirty {
            self.sort();
        }
        self.ensure_screen_resources(device);
        // A frame starts unproduced: what was written last frame is not what
        // this frame's consumers may sample. Externally provided resources
        // (no producing pass in this graph) stay available.
        reset_frame_availability(
            &mut self.resources,
            self.nodes
                .iter()
                .flat_map(|node| node.outputs.iter().map(String::as_str)),
        );

        let mut buffer = self.command_buffer.take().unwrap_or_else(|| {
            let pool = crate::rhi::command::pool::CommandPool::new(
                crate::rhi::command::pool::CommandPoolDesc::default(),
            );
            crate::rhi::command::buffer::CommandBuffer::new(
                pool,
                crate::rhi::command::buffer::CommandBufferDesc::default(),
            )
        });

        // Bug №209: this created the encoder, ran the passes and then dropped
        // it on the floor — no `begin`, no `finish`, no submit. Everything the
        // passes recorded was discarded, so the graph could never produce a
        // pixel no matter how correct the passes were. It is now a real
        // record-and-submit.
        if let Err(e) = buffer.begin() {
            crate::error!("graph", "command buffer begin failed: {e}");
            // Keep the reusable CPU-side buffer (#813/#987): dropping it on an
            // error path forces avoidable reallocations on the next frame.
            self.command_buffer = Some(buffer);
            device.cancel_presentation_frame();
            return;
        }
        let mut encoder = crate::rhi::command::encoder::CommandEncoder::new(buffer);

        // Execute passes in order
        let mut produced: std::collections::HashSet<String> = std::collections::HashSet::new();
        for &node_index in &self.execution_order {
            let node = &mut self.nodes[node_index];

            // Check if pass is enabled
            if !node.enabled {
                continue;
            }

            // Execute the pass.
            //
            // Bug №653: the counter was incremented *before* the call, so a
            // pass that returned early — no framebuffer, no pipeline, no
            // state — was counted as having run. The doc comment claimed the
            // counts were "of real executions", and nothing kept that true.
            //
            // Two numbers now: how many times the pass was dispatched, and how
            // many times it actually contributed something to the frame. The
            // first says the graph reached it; the second says it did the
            // work. Five of the seven passes were dispatching every frame and
            // contributing nothing, and the old counter called that "running".
            Self::record_inter_pass_barrier(&mut encoder, node, &produced);
            // RFS_GRAPH_TRACE: the pass order of a live frame, one line per
            // pass. Read next to a validation message, the last line names the
            // pass that recorded the failing command.
            if std::env::var_os("RFS_GRAPH_TRACE").is_some() {
                eprintln!("[graph] {}", node.name);
            }
            self.execution_counts[node_index] += 1;
            let outcome = node.execute(&mut encoder, context, scene, &self.resources);
            if outcome.recorded {
                mark_recorded_outputs(&mut self.resources, &node.outputs);
            }
            for output in &node.outputs {
                produced.insert(output.clone());
            }
            if outcome.recorded {
                self.recorded_counts[node_index] += 1;
            } else if let Some(reason) = &outcome.reason {
                // The reason is worth a line, but not a line per frame: the
                // renderer logs a summary when it changes, and this is the
                // detail behind it.
                self.skip_reasons.insert(node.name.clone(), reason.clone());
            }
        }

        let recorded = encoder.command_count();
        let finished = match encoder.finish() {
            Ok(buffer) => buffer,
            Err(e) => {
                crate::error!("graph", "command buffer finish failed: {e}");
                // `finish` consumed the encoder/buffer; recreate a fresh reusable
                // buffer so the next frame keeps the #813 reuse contract (#987).
                let pool = crate::rhi::command::pool::CommandPool::new(
                    crate::rhi::command::pool::CommandPoolDesc::default(),
                );
                self.command_buffer = Some(crate::rhi::command::buffer::CommandBuffer::new(
                    pool,
                    crate::rhi::command::buffer::CommandBufferDesc::default(),
                ));
                device.cancel_presentation_frame();
                return;
            }
        };

        // An empty list is not submitted: `submit_commands` refuses it, and
        // reporting "nothing was recorded" is more useful than a backend error
        // about an empty recording. This used to be the normal case, while every
        // pass was still a stub (#186), and the emptiness is what told us the
        // graph was inert. Passes record now, so an empty frame means something
        // broke on the way to the recorder, and the warning below says so.
        if recorded == 0 {
            crate::warn!("graph", "recorded no commands; nothing submitted");
            // Bug №282: the renderer already acquired the image and armed a
            // presentation frame, so an acquire semaphore is signalled with
            // nothing left to wait on it. The next acquire of that slot then
            // fails with "semaphore must not have any pending operations".
            device.cancel_presentation_frame();
            self.command_buffer = Some(finished);
            return;
        }

        // Counted before submission, while the commands are still ours to inspect:
        // `submit_recorded` hands the list to the backend, and a draw's vertex and
        // index counts exist only while the command is a command. See `FrameDraws`.
        self.last_frame_draws = Self::count_draws(finished.commands());

        if let Err(e) = device.submit_recorded(finished.commands()) {
            crate::error!("graph", "command submission failed: {e}");
            // The acquire semaphore was armed and the frame will never run:
            // draining it is what makes the next acquire of the slot legal,
            // and presenting an unrendered image is worse than dropping it.
            device.cancel_presentation_frame();
        }
        // Reuse the CPU-side command buffer next frame (#813). `begin()` on an
        // executable buffer clears the command list while retaining capacity.
        self.command_buffer = Some(finished);
    }

    /// Record the graph's passes and hand back the commands, without
    /// submitting them.
    ///
    /// Exists so the recording can be asserted on directly. `execute` submits,
    /// which needs a real swapchain and produces no observable value, so the
    /// command list was previously untestable — and an untestable list is how a
    /// graph that records nothing passes every test.
    pub fn record(
        &mut self,
        context: &mut RenderContext,
        scene: &mut Scene,
    ) -> Vec<crate::rhi::command::commands::Command> {
        if self.dirty {
            self.sort();
        }
        let device = context.device().clone();
        self.ensure_screen_resources(&device);
        // Same per-frame reset as `execute`: a recording is one frame, and
        // resources no pass in this graph produces stay externally available.
        reset_frame_availability(
            &mut self.resources,
            self.nodes
                .iter()
                .flat_map(|node| node.outputs.iter().map(String::as_str)),
        );

        let mut buffer = self.command_buffer.take().unwrap_or_else(|| {
            let pool = crate::rhi::command::pool::CommandPool::new(
                crate::rhi::command::pool::CommandPoolDesc::default(),
            );
            crate::rhi::command::buffer::CommandBuffer::new(
                pool,
                crate::rhi::command::buffer::CommandBufferDesc::default(),
            )
        });
        if let Err(e) = buffer.begin() {
            crate::error!("graph", "command buffer begin failed: {e}");
            // Keep the reusable CPU-side buffer (#813/#987).
            self.command_buffer = Some(buffer);
            return Vec::new();
        }
        let mut encoder = crate::rhi::command::encoder::CommandEncoder::new(buffer);

        let mut produced: std::collections::HashSet<String> = std::collections::HashSet::new();
        for &node_index in &self.execution_order {
            let node = &mut self.nodes[node_index];
            if !node.enabled {
                continue;
            }
            // Counted on the recording path too, not only on the submitting one.
            // Tests drive passes through `record`, and a counter that only moved on
            // `execute` would report every inspected pass as never run — which is
            // worse than having no counter, because it looks like a finding.
            //
            // And counted the same way as on the submitting path: dispatched
            // and recorded are two numbers, not one. Bug №653.
            Self::record_inter_pass_barrier(&mut encoder, node, &produced);
            // RFS_GRAPH_TRACE: the pass order of a live frame, one line per
            // pass. Read next to a validation message, the last line names the
            // pass that recorded the failing command.
            if std::env::var_os("RFS_GRAPH_TRACE").is_some() {
                eprintln!("[graph] {}", node.name);
            }
            self.execution_counts[node_index] += 1;
            let outcome = node.execute(&mut encoder, context, scene, &self.resources);
            if outcome.recorded {
                mark_recorded_outputs(&mut self.resources, &node.outputs);
            }
            for output in &node.outputs {
                produced.insert(output.clone());
            }
            if outcome.recorded {
                self.recorded_counts[node_index] += 1;
            } else if let Some(reason) = &outcome.reason {
                self.skip_reasons.insert(node.name.clone(), reason.clone());
            }
        }

        // `finish` moves the commands into the buffer; cloning them out is what
        // makes the list inspectable without a GPU round trip.
        match encoder.finish() {
            Ok(buffer) => {
                // Same reason as in `execute`: counted while the list is still ours.
                self.last_frame_draws = Self::count_draws(buffer.commands());
                let commands = buffer.commands().to_vec();
                // Reuse the CPU-side command buffer next frame (#813).
                self.command_buffer = Some(buffer);
                commands
            }
            Err(e) => {
                crate::error!("graph", "command buffer finish failed: {e}");
                // `finish` consumed the encoder/buffer; recreate a fresh reusable
                // buffer so the next frame keeps the #813 reuse contract (#987).
                let pool = crate::rhi::command::pool::CommandPool::new(
                    crate::rhi::command::pool::CommandPoolDesc::default(),
                );
                self.command_buffer = Some(crate::rhi::command::buffer::CommandBuffer::new(
                    pool,
                    crate::rhi::command::buffer::CommandBufferDesc::default(),
                ));
                Vec::new()
            }
        }
    }

    /// Get a pass by name
    pub fn get_pass_mut(&mut self, name: &str) -> Option<&mut RenderPassNode> {
        self.node_indices.get(name).map(|&i| &mut self.nodes[i])
    }

    /// Get all passes
    pub fn passes(&self) -> &[RenderPassNode] {
        &self.nodes
    }

    /// Get execution order
    pub fn execution_order(&self) -> &[usize] {
        &self.execution_order
    }

    /// Count the draws in a recorded command list.
    ///
    /// Only `Draw` and `DrawIndexed` are counted: a dispatch is not a draw, and
    /// counting it would make "draw calls" mean something else on machines that
    /// happen to compute more than they draw.
    fn count_draws(commands: &[crate::rhi::command::commands::Command]) -> FrameDraws {
        use crate::rhi::command::commands::Command;
        let mut out = FrameDraws::default();
        for command in commands {
            match command {
                Command::Draw {
                    vertex_count,
                    instance_count,
                    ..
                } => {
                    out.draws += 1;
                    out.vertices += vertex_count.saturating_mul(*instance_count);
                }
                Command::DrawIndexed {
                    index_count,
                    instance_count,
                    ..
                } => {
                    out.draws += 1;
                    let touched = index_count.saturating_mul(*instance_count);
                    out.vertices += touched;
                    out.triangles += touched / 3;
                }
                _ => {}
            }
        }
        out
    }

    /// What the last recorded frame drew, taken so it cannot be counted twice.
    pub fn take_last_frame_draws(&mut self) -> FrameDraws {
        std::mem::take(&mut self.last_frame_draws)
    }

    /// How many times each pass has been dispatched, in execution order.
    ///
    /// Bug №313. The question this answers is "did the graph reach this
    /// subsystem", and nothing else in the build can answer it. A pass can be
    /// written, compiled, linted, documented and exported, and never execute
    /// once — which is precisely the state five of the seven passes were in:
    /// their pipelines were never created, their resources never allocated, and
    /// every build stayed green because there were no commands to object to.
    ///
    /// **"Dispatched", not "did the work".** A pass that was called and
    /// returned early is counted here. For the question that actually matters —
    /// did the pass contribute to a frame — see
    /// [`passes_without_work`](Self::passes_without_work) and
    /// [`recorded_counts`](Self::recorded_counts).
    ///
    /// Reported in execution order rather than insertion order, because the
    /// interesting comparison is against the order the frame is supposed to
    /// draw in, and insertion order would hide that two passes claiming to be
    /// sequential are not.
    ///
    /// Bug №653: every pass is listed, including one the topological sort
    /// could not place. The sort used to drop the unplaceable nodes silently,
    /// and since the counters were read off that order, a pass in a dependency
    /// cycle was invisible here — to the instrument built to find exactly that.
    pub fn pass_execution_counts(&self) -> Vec<(String, u64)> {
        let mut counts: Vec<(String, u64)> = self
            .execution_order
            .iter()
            .map(|&i| {
                let node = &self.nodes[i];
                (
                    node.name.clone(),
                    self.execution_counts.get(i).copied().unwrap_or(0),
                )
            })
            .collect();
        // Anything the sort could not place, in the order it was added.
        for (i, node) in self.nodes.iter().enumerate() {
            if !self.execution_order.contains(&i) {
                counts.push((
                    node.name.clone(),
                    self.execution_counts.get(i).copied().unwrap_or(0),
                ));
            }
        }
        counts
    }

    /// How many times each pass actually contributed to a frame, in execution
    /// order. Bug №653.
    ///
    /// The counterpart to [`pass_execution_counts`](Self::pass_execution_counts):
    /// that one says the graph reached the pass, this one says the pass did
    /// something. A pass can be dispatched every frame and contribute nothing,
    /// and that is exactly the state the instrument could not see before.
    pub fn recorded_counts(&self) -> Vec<(String, u64)> {
        let mut counts: Vec<(String, u64)> = self
            .execution_order
            .iter()
            .map(|&i| {
                let node = &self.nodes[i];
                (
                    node.name.clone(),
                    self.recorded_counts.get(i).copied().unwrap_or(0),
                )
            })
            .collect();
        for (i, node) in self.nodes.iter().enumerate() {
            if !self.execution_order.contains(&i) {
                counts.push((
                    node.name.clone(),
                    self.recorded_counts.get(i).copied().unwrap_or(0),
                ));
            }
        }
        counts
    }

    /// Passes that were dispatched but never contributed anything, with the
    /// reason. Bug №653.
    ///
    /// This is the list that answers "which subsystems are written and
    /// connected to nothing". A name on it is a pass the graph called and the
    /// pass declined to work — no pipeline, no framebuffer, no state — and the
    /// reason says which.
    pub fn passes_without_work(&self) -> Vec<(String, String)> {
        self.execution_order
            .iter()
            .filter_map(|&i| {
                let dispatched = self.execution_counts.get(i).copied().unwrap_or(0);
                let recorded = self.recorded_counts.get(i).copied().unwrap_or(0);
                if dispatched == 0 || recorded >= dispatched {
                    return None;
                }
                let name = self.nodes[i].name.clone();
                let reason = self
                    .skip_reasons
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| "recorded nothing".to_string());
                Some((name, reason))
            })
            .collect()
    }

    /// Names of passes that have never been dispatched.
    ///
    /// The same defect class as [`pass_execution_counts`](Self::pass_execution_counts),
    /// narrowed to the part that is actionable: a pass on this list is on this list
    /// because it was added to the graph and then not reached — disabled, or
    /// unreachable through the dependency sort.
    ///
    /// A pass that *was* dispatched and declined to work is not on this list; it
    /// is on [`passes_without_work`](Self::passes_without_work), which says why.
    /// The two are different failures and the names must not be conflated.
    pub fn never_executed(&self) -> Vec<String> {
        self.pass_execution_counts()
            .into_iter()
            .filter(|(_, count)| *count == 0)
            .map(|(name, _)| name)
            .collect()
    }

    /// A one-line summary of what actually ran, for a diagnostic overlay or a log.
    ///
    /// Bug №653: the summary now says both things the graph knows — how many
    /// times each pass was dispatched, and how many of those dispatches
    /// contributed to the frame. A pass dispatched 60 times and recorded 0
    /// times reads `geometryx60!0`, and the `!` is the finding: the pass is
    /// being called sixty times a second and doing nothing.
    pub fn execution_summary(&self) -> String {
        if self.nodes.is_empty() {
            return "<no passes>".to_string();
        }
        // Looked up by name rather than zipped: the two lists are built
        // separately, and a zip would silently pair the wrong numbers if their
        // order ever diverged — which is exactly the kind of quiet wrong
        // answer this instrument exists to avoid.
        let worked: HashMap<String, u64> = self.recorded_counts().into_iter().collect();
        let parts: Vec<String> = self
            .pass_execution_counts()
            .into_iter()
            .map(|(name, count)| match worked.get(&name) {
                Some(worked) if *worked == count => format!("{name}x{count}"),
                Some(worked) => format!("{name}x{count}!{worked}"),
                None => format!("{name}x{count}"),
            })
            .collect();
        let idle = self.passes_without_work().len();
        let never = self.never_executed().len();
        format!(
            "{} ({} never ran, {} did no work)",
            parts.join(" "),
            never,
            idle
        )
    }

    /// Mark graph as dirty (needs re-sorting)
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }
}

impl Default for RenderGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::rhi::command::commands::Command;

    use super::{mark_recorded_outputs, reset_frame_availability, RenderGraph};
    use crate::render::graph::{GraphResource, ResourceUsage};
    use crate::rhi::Format;
    use std::collections::HashMap;

    /// The per-frame marks are what tells FXAA/present that a toggled-off
    /// producer did not write its image this frame (Bug №852). A view that
    /// survives the toggle must not read as a write.
    #[test]
    fn a_frame_resets_marks_and_only_a_recorded_pass_marks_its_outputs() {
        let resource = |name: &str| {
            GraphResource::new_texture(
                name.to_string(),
                64,
                64,
                Format::RGBA8_UNORM,
                ResourceUsage::Sampled,
            )
        };
        let mut resources = HashMap::new();
        resources.insert("final".to_string(), resource("final"));
        resources.insert(
            "postprocess_bloom".to_string(),
            resource("postprocess_bloom"),
        );

        // `final` is an output of a pass in this graph; `postprocess_bloom`
        // is provided from outside and has no producer to wait for.
        reset_frame_availability(&mut resources, ["final"].into_iter());
        assert!(
            !resources["final"].written_this_frame,
            "a pass output starts unwritten until the pass records"
        );
        assert!(
            resources["postprocess_bloom"].written_this_frame,
            "a resource with no producing pass is external and stays available"
        );

        mark_recorded_outputs(&mut resources, &["final".to_string()]);
        assert!(resources["final"].written_this_frame);
    }

    /// A frame that recorded nothing must count as nothing, not as a busy one:
    /// the summary line is what says "did this graph do work", and a non-zero
    /// on an empty list would answer that question with a lie.
    #[test]
    fn an_empty_command_list_counts_as_nothing_drawn() {
        let counts = RenderGraph::count_draws(&[]);
        assert_eq!(counts.draws, 0);
        assert_eq!(counts.triangles, 0);
        assert_eq!(counts.vertices, 0);
    }

    /// Draw and DrawIndexed are draws; a dispatch is not, and a non-indexed
    /// draw touches vertices without producing triangles.
    #[test]
    fn only_draws_are_counted_and_triangles_come_from_indices() {
        let counts = RenderGraph::count_draws(&[
            Command::Dispatch { x: 1, y: 1, z: 1 },
            Command::Draw {
                vertex_count: 100,
                instance_count: 2,
                first_vertex: 0,
                first_instance: 0,
            },
            Command::EndRenderPass,
            Command::DrawIndexed {
                index_count: 300,
                instance_count: 1,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            },
        ]);
        assert_eq!(counts.draws, 2);
        assert_eq!(counts.vertices, 100 * 2 + 300);
        assert_eq!(counts.triangles, 300 / 3);
    }

    /// Instances multiply, and the multiplication saturates: a wrapped product
    /// would report a tiny frame from a huge one, and the summary is read by
    /// humans deciding whether the renderer is doing anything at all.
    #[test]
    fn an_overflowing_draw_saturates_instead_of_wrapping_to_a_tiny_number() {
        let counts = RenderGraph::count_draws(&[Command::Draw {
            vertex_count: u32::MAX,
            instance_count: 2,
            first_vertex: 0,
            first_instance: 0,
        }]);
        assert_eq!(counts.draws, 1);
        assert_eq!(counts.vertices, u32::MAX);
    }
}

#[cfg(test)]
mod frame_availability_in_execution {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use crate::render::core::RenderContext;
    use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass, RenderPassNode};
    use crate::render::graph::{GraphResource, RenderGraph, ResourceUsage};
    use crate::render::passes::fxaa::FxaaPass;
    use crate::render::scene::Scene;
    use crate::rhi::backend::common::BackendResource;
    use crate::rhi::{
        CommandEncoder, Device, Extent2D, Format, GraphicsApi, PhysicalDevice, PhysicalDeviceType,
        Queue, QueueFlags, TextureDesc, TextureUsage,
    };

    /// No GPU: the default RHI implementations already hand out CPU-side
    /// objects, which is all the graph's record path needs here.
    struct CpuBackend;

    impl BackendResource for CpuBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }
    }

    fn cpu_device() -> Arc<Device> {
        let queue = Queue {
            family_index: 0,
            index: 0,
            flags: QueueFlags::GRAPHICS,
        };
        Arc::new(Device::from_parts(
            PhysicalDevice {
                name: "graph availability test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![queue],
            Box::new(CpuBackend),
        ))
    }

    /// A resource with a real view, so selection can only be decided by the
    /// per-frame written mark.
    fn colour_resource(name: &str) -> GraphResource {
        let texture = crate::rhi::Texture::new(TextureDesc {
            width: 64,
            height: 64,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED | TextureUsage::COLOR_ATTACHMENT,
            ..Default::default()
        });
        let view = texture.create_default_view();
        let mut resource = GraphResource::new_texture(
            name.to_string(),
            64,
            64,
            Format::RGBA8_UNORM,
            ResourceUsage::Sampled,
        );
        resource.texture = Some(texture);
        resource.view = Some(view);
        resource
    }

    struct Producer {
        name: &'static str,
        outputs: Vec<String>,
    }

    impl RenderPass for Producer {
        fn name(&self) -> &str {
            self.name
        }

        fn dependencies(&self) -> &[PassDependency] {
            &[]
        }

        fn outputs(&self) -> &[String] {
            &self.outputs
        }

        fn execute(
            &mut self,
            _encoder: &mut CommandEncoder,
            _context: &mut RenderContext,
            _scene: &mut Scene,
            _resources: &HashMap<String, GraphResource>,
        ) -> PassOutcome {
            PassOutcome::recorded()
        }
    }

    /// Resolves FXAA's source exactly as the real pass does.
    struct SourceProbe {
        seen: Arc<Mutex<Option<&'static str>>>,
    }

    impl RenderPass for SourceProbe {
        fn name(&self) -> &str {
            "consumer"
        }

        fn dependencies(&self) -> &[PassDependency] {
            &[]
        }

        fn outputs(&self) -> &[String] {
            &[]
        }

        fn execute(
            &mut self,
            _encoder: &mut CommandEncoder,
            _context: &mut RenderContext,
            _scene: &mut Scene,
            resources: &HashMap<String, GraphResource>,
        ) -> PassOutcome {
            let source = FxaaPass::resolve_source(resources).map(|(name, _, _)| name);
            *self.seen.lock().expect("source probe") = source;
            PassOutcome::skipped("source probe")
        }
    }

    /// The real `record` path, not the helper: switching the bloom pass off in
    /// the graph must move FXAA to scene_color even though the bloom resource
    /// keeps its view, and switching it back on must restore bloom. This is
    /// red on the old view-based choice. Bug №852 (H1/H2).
    #[test]
    fn a_pass_switched_off_in_the_graph_moves_the_consumer_to_its_fallback() {
        let device = cpu_device();
        let mut context = RenderContext::headless(device);
        let mut scene = Scene::new("availability");
        let seen = Arc::new(Mutex::new(None));

        let mut graph = RenderGraph::new();
        graph.add_resource("postprocess_bloom", colour_resource("postprocess_bloom"));
        graph.add_resource("scene_color", colour_resource("scene_color"));
        graph.add_pass(RenderPassNode::new(
            "scene-producer",
            Box::new(Producer {
                name: "scene-producer",
                outputs: vec!["scene_color".to_string()],
            }),
        ));
        graph.add_pass(RenderPassNode::new(
            "bloom-producer",
            Box::new(Producer {
                name: "bloom-producer",
                outputs: vec!["postprocess_bloom".to_string()],
            }),
        ));
        graph.add_pass(RenderPassNode::new(
            "consumer",
            Box::new(SourceProbe { seen: seen.clone() }),
        ));
        graph.add_dependency(
            "consumer",
            "scene-producer",
            "scene_color",
            ResourceUsage::Sampled,
        );
        graph.add_dependency(
            "consumer",
            "bloom-producer",
            "postprocess_bloom",
            ResourceUsage::Sampled,
        );

        graph
            .get_pass_mut("bloom-producer")
            .expect("bloom producer")
            .set_enabled(false);
        graph.mark_dirty();
        let _ = graph.record(&mut context, &mut scene);
        assert_eq!(
            *seen.lock().expect("source probe"),
            Some("scene_color"),
            "a switched-off bloom must not be sampled through its surviving view"
        );

        graph
            .get_pass_mut("bloom-producer")
            .expect("bloom producer")
            .set_enabled(true);
        let _ = graph.record(&mut context, &mut scene);
        assert_eq!(
            *seen.lock().expect("source probe"),
            Some("postprocess_bloom"),
            "a recorded bloom is the preferred source again"
        );
    }

    /// The catalog declares two full-screen depth images ("depth" and
    /// "scene_depth"), but a resource nobody reads must not be allocated.
    /// `ensure_screen_resources` used to create them unconditionally.
    #[test]
    fn an_unread_catalog_depth_is_not_allocated() {
        let device = cpu_device();
        let mut context = RenderContext::headless(device.clone());
        context.resolution = Extent2D::new(64, 64);
        context.presentation_extent = Extent2D::new(64, 64);
        let mut scene = Scene::new("depth demand");

        let mut graph = RenderGraph::new();
        graph.add_pass(RenderPassNode::new(
            "noop",
            Box::new(Producer {
                name: "noop",
                outputs: Vec::new(),
            }),
        ));
        graph.initialize(&device, &context, &mut scene);
        graph.execute(&device, &mut context, &mut scene);

        for name in ["depth", "scene_depth"] {
            let depth = graph.get_resource(name).expect("catalog entry");
            assert!(
                depth.texture().is_none(),
                "{name}: no pass reads it, so allocating a full-screen depth image is waste"
            );
        }
    }

    /// The other half of the same rule: as soon as a pass reads the depth, the
    /// image is allocated. Without this the "not allocated" assertion above
    /// could pass for the wrong reason (nothing ever being created).
    #[test]
    fn a_read_catalog_depth_is_allocated() {
        let device = cpu_device();
        let mut context = RenderContext::headless(device.clone());
        context.resolution = Extent2D::new(64, 64);
        context.presentation_extent = Extent2D::new(64, 64);
        let mut scene = Scene::new("depth demand");

        let mut graph = RenderGraph::new();
        graph.add_pass(RenderPassNode::new(
            "depth producer",
            Box::new(Producer {
                name: "depth producer",
                outputs: Vec::new(),
            }),
        ));
        graph.add_pass(RenderPassNode::new(
            "depth consumer",
            Box::new(Producer {
                name: "depth consumer",
                outputs: Vec::new(),
            }),
        ));
        graph.add_dependency(
            "depth consumer",
            "depth producer",
            "depth",
            ResourceUsage::Sampled,
        );
        graph.initialize(&device, &context, &mut scene);
        graph.execute(&device, &mut context, &mut scene);

        let depth = graph.get_resource("depth").expect("catalog entry");
        assert!(
            depth.texture().is_some(),
            "a pass reads depth, so the graph must allocate it"
        );
    }
}

#[cfg(test)]
mod bug_207_cycle {
    use super::RenderGraph;
    use crate::render::core::RenderContext;
    use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass, RenderPassNode};
    use crate::render::graph::{GraphResource, ResourceUsage};
    use crate::render::scene::Scene;
    use crate::rhi::CommandEncoder;
    use std::collections::HashMap;

    struct NullPass(String);

    impl RenderPass for NullPass {
        fn name(&self) -> &str {
            &self.0
        }
        fn dependencies(&self) -> &[PassDependency] {
            &[]
        }
        fn outputs(&self) -> &[String] {
            &[]
        }
        fn execute(
            &mut self,
            _encoder: &mut CommandEncoder,
            _context: &mut RenderContext,
            _scene: &mut Scene,
            _resources: &HashMap<String, GraphResource>,
        ) -> PassOutcome {
            PassOutcome::skipped("cycle-probe stub")
        }
    }

    fn node(name: &str, depends_on: &str) -> RenderPassNode {
        RenderPassNode {
            name: name.to_string(),
            pass: Box::new(NullPass(name.to_string())),
            dependencies: vec![PassDependency::new(
                depends_on,
                "noise",
                ResourceUsage::Sampled,
            )],
            outputs: Vec::new(),
            enabled: true,
            execution_order: 0,
        }
    }

    // Bug №207: a dependency cycle used to leave nodes out of the order
    // silently. Today every node stays in the order and the cycle is
    // declared, so nothing is quietly dropped.
    #[test]
    fn a_dependency_cycle_is_declared_and_every_node_stays_in_the_order() {
        let mut graph = RenderGraph::new();
        graph.add_pass(node("a", "b"));
        graph.add_pass(node("b", "a"));

        graph.sort();

        let order = graph.execution_order();
        assert_eq!(
            order.len(),
            2,
            "both cycle members must stay in the order, got {order:?}"
        );
        assert!(
            order.contains(&0) && order.contains(&1),
            "cycle members run in their addition order, got {order:?}"
        );
    }

    // The happy path still sorts: a dependent pass comes after its producer.
    #[test]
    fn a_fresh_pass_still_sorts_after_its_producer() {
        let mut graph = RenderGraph::new();
        graph.add_pass(node("producer", "nonexistent"));
        graph.add_pass(node("fresh", "producer"));

        graph.sort();

        assert_eq!(graph.execution_order(), &[0, 1]);
    }

    /// The barrier rule: a pass that reads a resource an earlier pass wrote in
    /// this frame needs an explicit memory dependency.
    #[test]
    fn a_consumer_of_an_earlier_passes_output_is_detected() {
        let mut producer = node("producer", "missing");
        producer.dependencies.clear();
        producer.outputs = vec!["depth".to_string()];
        let mut consumer = node("consumer", "producer");
        consumer.dependencies = vec![PassDependency::new(
            "producer",
            "depth",
            ResourceUsage::Sampled,
        )];

        let mut produced = std::collections::HashSet::new();
        assert!(!RenderGraph::reads_a_produced_resource(
            &consumer, &produced
        ));
        produced.insert("depth".to_string());
        assert!(
            RenderGraph::reads_a_produced_resource(&consumer, &produced),
            "a pass reading what an earlier pass wrote needs the barrier"
        );
        // A dependency on a resource nobody produced is not a memory edge.
        let stranger = node("stranger", "elsewhere");
        assert!(!RenderGraph::reads_a_produced_resource(
            &stranger, &produced
        ));
    }
}
