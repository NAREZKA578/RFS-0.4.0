//! The descriptor forms a D3D12 view chooses between.
//!
//! A non-array form has no `FirstArraySlice`: a plain `D2`/`D1` view whose
//! `base_layer` is nonzero used to read layer 0, which broke per-face views
//! (shadow maps). The pure form builders are pinned here.

use crate::resource::TextureViewType;
use crate::types::TextureDimensions;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
    D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
    D3D12_RTV_DIMENSION_TEXTURE3D, D3D12_SRV_DIMENSION_TEXTURE2D,
    D3D12_SRV_DIMENSION_TEXTURE2DARRAY, D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY,
    D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
};

use super::descriptors::{dsv_desc_for, rtv_desc_for, srv_desc_for, DescriptorWindow};

fn window(
    view_type: TextureViewType,
    dimensions: TextureDimensions,
    base_mip: u32,
    mips: u32,
    base_layer: u32,
    layers: u32,
) -> DescriptorWindow {
    DescriptorWindow {
        view_type,
        dimensions,
        multisampled: false,
        base_mip,
        mip_levels: mips,
        base_layer,
        layer_count: layers,
    }
}

fn format() -> windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT {
    crate::backend::d3d12::convert::dxgi_format(crate::types::Format::RGBA8_UNORM).unwrap()
}

#[test]
fn a_single_layer_at_a_nonzero_base_reads_through_the_array_form() {
    let srv = srv_desc_for(
        window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 3, 1),
        format(),
    )
    .expect("a per-layer SRV");
    assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { srv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 3);
    assert_eq!(anonymous.ArraySize, 1);

    // Layer 0 keeps the plain form.
    let srv = srv_desc_for(
        window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 0, 1),
        format(),
    )
    .expect("a plain SRV");
    assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2D);
}

#[test]
fn a_cube_face_window_uses_the_cube_array_form() {
    let srv = srv_desc_for(
        window(TextureViewType::Cube, TextureDimensions::Cube, 0, 1, 6, 6),
        format(),
    )
    .expect("a cube face window");
    assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY);
    let anonymous = unsafe { srv.Anonymous.TextureCubeArray };
    assert_eq!(anonymous.First2DArrayFace, 6);
    assert_eq!(anonymous.NumCubes, 1);

    // The whole cube keeps the plain cube form.
    let srv = srv_desc_for(
        window(TextureViewType::Cube, TextureDimensions::Cube, 0, 1, 0, 6),
        format(),
    )
    .expect("a whole cube");
    assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBE);
}

#[test]
fn a_multisampled_view_with_a_base_layer_is_the_ms_array_form() {
    let mut shape = window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 2, 2);
    shape.multisampled = true;
    let srv = srv_desc_for(shape, format()).expect("MS array SRV");
    assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY);
    let anonymous = unsafe { srv.Anonymous.Texture2DMSArray };
    assert_eq!(anonymous.FirstArraySlice, 2);
    assert_eq!(anonymous.ArraySize, 2);
}

#[test]
fn a_plain_2d_attachment_with_a_base_layer_is_a_2d_array_rtv() {
    let shape = window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 5, 1);
    let rtv = rtv_desc_for(shape, format(), 0, 0).expect("per-layer RTV");
    assert_eq!(rtv.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { rtv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 5);
    assert_eq!(anonymous.ArraySize, 1);

    let shape = window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 0, 1);
    let rtv = rtv_desc_for(shape, format(), 0, 0).expect("plain RTV");
    assert_eq!(rtv.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2D);
}

#[test]
fn attachment_mip_and_layer_are_relative_to_the_view_window() {
    let shape = window(TextureViewType::D2, TextureDimensions::D2, 1, 2, 4, 4);
    let rtv = rtv_desc_for(shape, format(), 1, 2).expect("windowed RTV");
    assert_eq!(rtv.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { rtv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.MipSlice, 2, "base mip 1 + attachment mip 1");
    assert_eq!(anonymous.FirstArraySlice, 6, "base layer 4 + attachment 2");
    // Out of the window is refused, not clamped onto another subresource.
    assert!(rtv_desc_for(shape, format(), 2, 0).is_err());
    assert!(rtv_desc_for(shape, format(), 0, 4).is_err());
}

#[test]
fn a_per_face_depth_attachment_names_its_face() {
    let shape = window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 3, 1);
    let dsv = dsv_desc_for(shape, format(), 0, 0).expect("per-face DSV");
    assert_eq!(dsv.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { dsv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 3);
    assert_eq!(anonymous.ArraySize, 1);

    let shape = window(TextureViewType::D2, TextureDimensions::D2, 0, 1, 0, 1);
    let dsv = dsv_desc_for(shape, format(), 0, 0).expect("plain DSV");
    assert_eq!(dsv.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2D);
}

#[test]
fn a_3d_attachment_writes_one_depth_slice() {
    let shape = window(TextureViewType::D3, TextureDimensions::D3, 0, 1, 0, 1);
    let rtv = rtv_desc_for(shape, format(), 0, 5).expect("3D RTV");
    assert_eq!(rtv.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE3D);
    let anonymous = unsafe { rtv.Anonymous.Texture3D };
    assert_eq!(anonymous.FirstWSlice, 5);
    assert_eq!(anonymous.WSize, 1);
}
