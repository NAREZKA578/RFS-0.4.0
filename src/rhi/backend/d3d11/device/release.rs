//! Release: kind-checked removal from the handle table, the descriptor-set
//! store, and the tracked-object accounting.

use crate::backend::common::ReleaseKind;

use super::{D3D11Device, D3DObject};

impl D3D11Device {
    /// E2: the kind is part of the contract, not decoration.
    ///
    /// The old implementation ignored it and removed whatever handle it was
    /// given: `release(Image, buffer_handle)` destroyed the buffer, and a
    /// mismatched kind could free an object another resource still owned.
    /// Only an entry whose tracked variant matches the requested kind is
    /// removed now; anything else is a no-op, which also makes a repeated
    /// release harmless.
    pub(super) fn release(&self, kind: ReleaseKind, object: u64) {
        self.release_many(&[(kind, object)]);
    }

    pub(super) fn release_many(&self, objects: &[(ReleaseKind, u64)]) {
        let mut dead: Vec<D3DObject> = Vec::new();
        let mut dead_sets: Vec<u64> = Vec::new();
        if let Ok(mut table) = self.handles.lock() {
            for (kind, object) in objects {
                let matches = match kind {
                    ReleaseKind::Buffer => {
                        matches!(table.map.get(object), Some(D3DObject::Buffer(_)))
                    }
                    ReleaseKind::Image => {
                        matches!(table.map.get(object), Some(D3DObject::Texture(_)))
                    }
                    // A texture view now owns its own descriptor entry; the
                    // texture entry stays untouched, so releasing a view never
                    // destroys the resource it reads.
                    ReleaseKind::ImageView => {
                        matches!(table.map.get(object), Some(D3DObject::View(_)))
                    }
                    ReleaseKind::Framebuffer => {
                        matches!(table.map.get(object), Some(D3DObject::Framebuffer(_)))
                    }
                    ReleaseKind::Sampler => {
                        matches!(table.map.get(object), Some(D3DObject::Sampler(_)))
                    }
                    ReleaseKind::ShaderModule => {
                        matches!(table.map.get(object), Some(D3DObject::Shader(_)))
                    }
                    ReleaseKind::DescriptorSetLayout => {
                        matches!(table.map.get(object), Some(D3DObject::Layout))
                    }
                    ReleaseKind::RenderPass => {
                        matches!(table.map.get(object), Some(D3DObject::Pass(_)))
                    }
                    ReleaseKind::GraphicsPipeline => {
                        matches!(table.map.get(object), Some(D3DObject::GraphicsPipeline(_)))
                    }
                    ReleaseKind::ComputePipeline => {
                        matches!(table.map.get(object), Some(D3DObject::ComputePipeline(_)))
                    }
                    // Descriptor sets live in `sets`, not in the handle table;
                    // they are dropped below.
                    ReleaseKind::DescriptorSet => {
                        dead_sets.push(*object);
                        false
                    }
                    ReleaseKind::PipelineLayout
                    | ReleaseKind::CommandPool
                    | ReleaseKind::CommandBuffer
                    | ReleaseKind::Fence
                    | ReleaseKind::Semaphore
                    | ReleaseKind::DescriptorPool => false,
                };
                if matches {
                    if let Some(entry) = table.map.remove(object) {
                        dead.push(entry);
                    }
                }
            }
        }
        if !dead_sets.is_empty() {
            let mut sets = self.sets.lock().unwrap();
            for handle in dead_sets {
                sets.remove(&handle);
            }
        }
        // Dropping the collected entries releases their COM references.
        drop(dead);
    }

    pub(super) fn release_texture(&self, texture: &crate::resource::Texture) {
        let Some(gpu) = texture.backend() else {
            return;
        };
        self.release(ReleaseKind::Image, gpu.handle);
    }

    pub(super) fn release_framebuffer(
        &self,
        framebuffer: &crate::command::pass::render::Framebuffer,
    ) {
        let Some(gpu) = framebuffer.backend() else {
            return;
        };
        self.release(ReleaseKind::Framebuffer, gpu.handle);
    }

    pub(super) fn release_texture_view(&self, view: &crate::resource::TextureView) {
        let Some(gpu) = view.backend() else {
            return;
        };
        // Only a `View` entry is removed: a view that reuses its texture's
        // handle (a swapchain buffer's) has no separate entry to free.
        self.release(ReleaseKind::ImageView, gpu.handle);
    }

    pub(super) fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        let Some(gpu) = buffer.backend() else {
            return;
        };
        self.release(ReleaseKind::Buffer, gpu.handle);
    }

    pub(super) fn release_sampler(&self, sampler: &crate::resource::Sampler) {
        let Some(gpu) = sampler.backend() else {
            return;
        };
        self.release(ReleaseKind::Sampler, gpu.handle);
    }

    pub(super) fn release_shader_module(&self, module: &crate::shader::module::ShaderModule) {
        let Some(gpu) = module.backend() else {
            return;
        };
        self.release(ReleaseKind::ShaderModule, gpu.handle);
    }

    pub(super) fn release_descriptor_set_layout(
        &self,
        layout: &crate::descriptor::layout::DescriptorSetLayout,
    ) {
        let Some(gpu) = layout.backend() else {
            return;
        };
        self.release(ReleaseKind::DescriptorSetLayout, gpu.handle);
    }

    pub(super) fn release_descriptor_set(&self, set: &crate::descriptor::set::DescriptorSet) {
        let Some(gpu) = set.backend() else {
            return;
        };
        // `sets` is keyed by this handle and holds every write made into the
        // set: keeping the entry after release leaks it and would hand stale
        // writes to anything that reused the handle.
        self.sets.lock().unwrap().remove(&gpu.handle);
        if gpu.memory != 0 {
            self.release(ReleaseKind::DescriptorPool, gpu.memory);
        }
    }

    pub(super) fn release_render_pass(&self, pass: &crate::command::pass::render::RenderPass) {
        let Some(gpu) = pass.backend() else {
            return;
        };
        self.release(ReleaseKind::RenderPass, gpu.handle);
    }

    pub(super) fn release_graphics_pipeline(&self, pipeline: &crate::pipeline::GraphicsPipeline) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        self.release(ReleaseKind::GraphicsPipeline, gpu.handle);
    }

    pub(super) fn release_compute_pipeline(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
    ) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        self.release(ReleaseKind::ComputePipeline, gpu.handle);
    }

    pub(super) fn tracked_object_count(&self) -> usize {
        self.handles.lock().unwrap().map.len()
    }

    pub(super) fn tracked_object_summary(&self) -> String {
        let table = self.handles.lock().unwrap();
        let mut buffer = 0usize;
        let mut texture = 0usize;
        let mut view = 0usize;
        let mut sampler = 0usize;
        let mut shader = 0usize;
        let mut graphics_pipeline = 0usize;
        let mut compute_pipeline = 0usize;
        let mut pass = 0usize;
        let mut framebuffer = 0usize;
        let mut layout = 0usize;
        for object in table.map.values() {
            match object {
                D3DObject::Buffer(_) => buffer += 1,
                D3DObject::Texture(_) => texture += 1,
                D3DObject::View(_) => view += 1,
                D3DObject::Sampler(_) => sampler += 1,
                D3DObject::Shader(_) => shader += 1,
                D3DObject::GraphicsPipeline(_) => graphics_pipeline += 1,
                D3DObject::ComputePipeline(_) => compute_pipeline += 1,
                D3DObject::Pass(_) => pass += 1,
                D3DObject::Framebuffer(_) => framebuffer += 1,
                D3DObject::Layout => layout += 1,
            }
        }
        format!(
            "buffers {buffer}, textures {texture}, views {view}, samplers {sampler}, \
             shaders {shader}, graphics pipelines {graphics_pipeline}, \
             compute pipelines {compute_pipeline}, passes {pass}, \
             framebuffers {framebuffer}, layouts {layout}"
        )
    }
}
