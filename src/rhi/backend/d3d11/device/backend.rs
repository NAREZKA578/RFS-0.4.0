//! The single `BackendResource` implementation.
//!
//! A trait implementation for a type cannot be split across modules (two
//! `impl BackendResource for D3D11Device` blocks conflict), so this module is
//! the one place that names the trait. Every method is a thin delegation to an
//! inherent method of the same name, grouped by topic in the sibling modules;
//! the public API and behaviour are unchanged.

use crate::backend::common::{BackendResource, ReleaseKind};
use crate::command::commands::Command;
use crate::command::pass::render::{Framebuffer, FramebufferDesc, RenderPass, RenderPassDesc};
use crate::descriptor::layout::{DescriptorSetLayout, DescriptorSetLayoutDesc};
use crate::descriptor::{DescriptorSet, DescriptorWrite};
use crate::error::RhiResult;
use crate::pipeline::compute::{ComputePipeline, ComputePipelineDesc};
use crate::pipeline::graphics::{GraphicsPipeline, GraphicsPipelineDesc};
use crate::resource::{
    Buffer, BufferDesc, Sampler, SamplerDesc, Texture, TextureDesc, TextureView, TextureViewDesc,
};
use crate::shader::module::{ShaderModule, ShaderModuleDesc};
use crate::types::{ClearValue, Format, GraphicsApi, IndexType};

use super::D3D11Device;

impl BackendResource for D3D11Device {
    fn as_raw(&self) -> *const () {
        self.as_raw()
    }

    fn backend_type(&self) -> GraphicsApi {
        self.backend_type()
    }

    fn create_buffer(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        self.create_buffer(desc)
    }

    fn upload_buffer(&self, buffer: &Buffer, data: &[u8]) -> RhiResult<()> {
        self.upload_buffer(buffer, data)
    }

    fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        self.create_texture(desc)
    }

    fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &TextureViewDesc,
    ) -> RhiResult<TextureView> {
        self.create_texture_view(texture, desc)
    }

    fn create_sampler(&self, desc: &SamplerDesc) -> RhiResult<Sampler> {
        self.create_sampler(desc)
    }

    fn upload_texture(&self, texture: &Texture, data: &[u8]) -> RhiResult<()> {
        self.upload_texture(texture, data)
    }

    fn create_shader_module(&self, desc: &ShaderModuleDesc) -> RhiResult<ShaderModule> {
        self.create_shader_module(desc)
    }

    fn create_descriptor_set_layout(
        &self,
        desc: &DescriptorSetLayoutDesc,
    ) -> RhiResult<DescriptorSetLayout> {
        self.create_descriptor_set_layout(desc)
    }

    fn create_descriptor_set(&self, layout: &DescriptorSetLayout) -> RhiResult<DescriptorSet> {
        self.create_descriptor_set(layout)
    }

    fn write_descriptors(&self, set: &DescriptorSet, writes: &[DescriptorWrite]) -> RhiResult<()> {
        self.write_descriptors(set, writes)
    }

    fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDesc,
        layout: &DescriptorSetLayout,
    ) -> RhiResult<ComputePipeline> {
        self.create_compute_pipeline(desc, layout)
    }

    fn dispatch_compute(
        &self,
        pipeline: &ComputePipeline,
        sets: &[&DescriptorSet],
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) -> RhiResult<()> {
        self.dispatch_compute(pipeline, sets, group_count_x, group_count_y, group_count_z)
    }

    fn download_buffer(&self, buffer: &Buffer, offset: u64, size: u64) -> RhiResult<Vec<u8>> {
        self.download_buffer(buffer, offset, size)
    }

    fn download_texture(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
    ) -> RhiResult<Vec<u8>> {
        self.download_texture(texture, mip_level, array_layer)
    }

    fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        self.create_render_pass(desc)
    }

    fn create_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
        self.create_framebuffer(desc)
    }

    fn create_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc,
        render_pass: &RenderPass,
        set_layouts: &[&DescriptorSetLayout],
    ) -> RhiResult<GraphicsPipeline> {
        self.create_graphics_pipeline(desc, render_pass, set_layouts)
    }

    fn wait_idle(&self) -> RhiResult<()> {
        self.wait_idle()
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

    fn release_framebuffer(&self, framebuffer: &crate::command::pass::render::Framebuffer) {
        self.release_framebuffer(framebuffer)
    }

    fn release_texture_view(&self, view: &crate::resource::TextureView) {
        self.release_texture_view(view)
    }

    fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        self.release_buffer(buffer)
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

    fn release_compute_pipeline(&self, pipeline: &ComputePipeline) {
        self.release_compute_pipeline(pipeline)
    }

    fn tracked_object_count(&self) -> usize {
        self.tracked_object_count()
    }

    fn tracked_object_summary(&self) -> String {
        self.tracked_object_summary()
    }

    fn submit_commands(&self, commands: &[Command]) -> RhiResult<()> {
        self.submit_commands(commands)
    }

    fn draw_framebuffer_indexed(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &GraphicsPipeline,
        sets: &[&DescriptorSet],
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

    fn presentation_render_pass_desc(&self, format: Format) -> RhiResult<RenderPassDesc> {
        self.presentation_render_pass_desc(format)
    }

    fn presentation_render_pass_desc_with_depth(
        &self,
        format: Format,
        depth_format: Format,
    ) -> RhiResult<RenderPassDesc> {
        self.presentation_render_pass_desc_with_depth(format, depth_format)
    }
}
