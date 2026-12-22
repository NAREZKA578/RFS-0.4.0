//! The single `BackendResource` implementation.
//!
//! A trait implementation for a type cannot be split across modules (two
//! `impl BackendResource for D3D12Device` blocks conflict), so this module is
//! the one place that names the trait. Every method is a thin delegation to an
//! inherent method of the same name, grouped by topic in the sibling modules;
//! the public API and behaviour are unchanged.

use super::*;

impl BackendResource for D3D12Device {
    fn as_raw(&self) -> *const () {
        self.as_raw()
    }

    fn backend_type(&self) -> GraphicsApi {
        self.backend_type()
    }

    fn wait_idle(&self) -> RhiResult<()> {
        self.wait_idle()
    }

    fn create_buffer(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        self.create_buffer(desc)
    }

    fn upload_buffer(&self, buffer: &Buffer, data: &[u8]) -> RhiResult<()> {
        self.upload_buffer(buffer, data)
    }

    fn download_buffer(&self, buffer: &Buffer, offset: u64, size: u64) -> RhiResult<Vec<u8>> {
        self.download_buffer(buffer, offset, size)
    }

    fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        self.create_texture(desc)
    }

    fn upload_texture(&self, texture: &Texture, data: &[u8]) -> RhiResult<()> {
        self.upload_texture(texture, data)
    }

    fn download_texture(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
    ) -> RhiResult<Vec<u8>> {
        self.download_texture(texture, mip_level, array_layer)
    }

    fn submit_commands(&self, commands: &[crate::command::commands::Command]) -> RhiResult<()> {
        self.submit_commands(commands)
    }

    fn release(&self, kind: ReleaseKind, object: u64) {
        self.release(kind, object)
    }

    fn release_many(&self, objects: &[(ReleaseKind, u64)]) {
        self.release_many(objects)
    }

    fn release_texture(&self, texture: &crate::resource::Texture) {
        self.release_texture(texture)
    }

    fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        self.release_buffer(buffer)
    }

    fn release_texture_view(&self, view: &crate::resource::TextureView) {
        self.release_texture_view(view)
    }

    fn release_framebuffer(&self, framebuffer: &crate::command::pass::render::Framebuffer) {
        self.release_framebuffer(framebuffer)
    }

    fn release_sampler(&self, sampler: &crate::resource::Sampler) {
        self.release_sampler(sampler)
    }

    fn release_shader_module(&self, module: &crate::shader::module::ShaderModule) {
        self.release_shader_module(module)
    }

    fn release_descriptor_set_layout(
        &self,
        layout: &crate::descriptor::layout::DescriptorSetLayout,
    ) {
        self.release_descriptor_set_layout(layout)
    }

    fn release_descriptor_set(&self, set: &crate::descriptor::set::DescriptorSet) {
        self.release_descriptor_set(set)
    }

    fn release_render_pass(&self, pass: &crate::command::pass::render::RenderPass) {
        self.release_render_pass(pass)
    }

    fn release_graphics_pipeline(&self, pipeline: &crate::pipeline::GraphicsPipeline) {
        self.release_graphics_pipeline(pipeline)
    }

    fn release_compute_pipeline(&self, pipeline: &crate::pipeline::compute::ComputePipeline) {
        self.release_compute_pipeline(pipeline)
    }

    fn tracked_object_count(&self) -> usize {
        self.tracked_object_count()
    }

    fn tracked_object_summary(&self) -> String {
        self.tracked_object_summary()
    }

    fn create_shader_module(
        &self,
        desc: &crate::shader::ShaderModuleDesc,
    ) -> RhiResult<crate::shader::ShaderModule> {
        self.create_shader_module(desc)
    }

    fn create_sampler(
        &self,
        desc: &crate::resource::SamplerDesc,
    ) -> RhiResult<crate::resource::Sampler> {
        self.create_sampler(desc)
    }

    fn create_descriptor_set_layout(
        &self,
        desc: &crate::descriptor::DescriptorSetLayoutDesc,
    ) -> RhiResult<crate::descriptor::DescriptorSetLayout> {
        self.create_descriptor_set_layout(desc)
    }

    fn create_descriptor_set(
        &self,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::descriptor::DescriptorSet> {
        self.create_descriptor_set(layout)
    }

    fn write_descriptors(
        &self,
        set: &crate::descriptor::DescriptorSet,
        writes: &[crate::descriptor::DescriptorWrite],
    ) -> RhiResult<()> {
        self.write_descriptors(set, writes)
    }

    fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &crate::resource::TextureViewDesc,
    ) -> RhiResult<TextureView> {
        self.create_texture_view(texture, desc)
    }

    fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        self.create_render_pass(desc)
    }

    fn create_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
        self.create_framebuffer(desc)
    }

    fn create_graphics_pipeline(
        &self,
        desc: &crate::pipeline::graphics::GraphicsPipelineDesc,
        render_pass: &crate::command::pass::render::RenderPass,
        set_layouts: &[&crate::descriptor::DescriptorSetLayout],
    ) -> RhiResult<crate::pipeline::GraphicsPipeline> {
        self.create_graphics_pipeline(desc, render_pass, set_layouts)
    }

    fn draw_framebuffer_indexed(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &crate::pipeline::GraphicsPipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        vertex_buffer: Option<(&Buffer, u32)>,
        index_buffer: Option<(&Buffer, u32)>,
        index_type: IndexType,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
        index_count: u32,
        first_index: u32,
        vertex_offset: i32,
        clear_values: &[ClearValue],
    ) -> RhiResult<()> {
        self.draw_framebuffer_indexed(
            framebuffer,
            pipeline,
            sets,
            vertex_buffer,
            index_buffer,
            index_type,
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
            index_count,
            first_index,
            vertex_offset,
            clear_values,
        )
    }

    fn create_compute_pipeline(
        &self,
        desc: &crate::pipeline::compute::ComputePipelineDesc,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::pipeline::compute::ComputePipeline> {
        self.create_compute_pipeline(desc, layout)
    }

    fn dispatch_compute(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) -> RhiResult<()> {
        self.dispatch_compute(pipeline, sets, group_count_x, group_count_y, group_count_z)
    }

    fn create_window_surface(
        &self,
        hinstance: u64,
        hwnd: u64,
    ) -> RhiResult<crate::present::WindowSurface> {
        self.create_window_surface(hinstance, hwnd)
    }

    fn create_swapchain(
        &self,
        surface: &crate::present::WindowSurface,
        request: crate::present::SwapchainRequest,
        old: Option<&mut crate::present::Swapchain>,
    ) -> RhiResult<crate::present::Swapchain> {
        self.create_swapchain(surface, request, old)
    }

    fn presentation_render_pass_desc(
        &self,
        format: crate::types::Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        self.presentation_render_pass_desc(format)
    }

    fn presentation_render_pass_desc_with_depth(
        &self,
        format: crate::types::Format,
        depth_format: crate::types::Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        self.presentation_render_pass_desc_with_depth(format, depth_format)
    }
}
