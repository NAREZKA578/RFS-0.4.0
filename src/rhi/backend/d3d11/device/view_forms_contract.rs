//! The descriptor forms a texture view chooses between.
//!
//! Every view used to be a TEXTURE2D of layer 0, mip 0 with the view type
//! ignored and per-layer/per-mip windows refused. These contracts pin the
//! pure form decisions: array/cube shapes carry their window, and a zero
//! count resolves to "the rest".

use crate::resource::{TextureDesc, TextureViewDesc, TextureViewType};
use crate::types::{Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};

use windows::Win32::Graphics::Direct3D::{
    D3D_SRV_DIMENSION_TEXTURE2D, D3D_SRV_DIMENSION_TEXTURE2DARRAY, D3D_SRV_DIMENSION_TEXTURECUBE,
    D3D_SRV_DIMENSION_TEXTURECUBEARRAY,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_DSV_DIMENSION_TEXTURE2DARRAY, D3D11_RTV_DIMENSION_TEXTURE2D,
    D3D11_RTV_DIMENSION_TEXTURE2DARRAY, D3D11_RTV_DIMENSION_TEXTURE3D,
};

use super::views::{dsv_desc, rtv_desc, shape_from_view, srv_desc, uav_desc};
use super::ViewShape;

fn dxgi(format: Format) -> windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT {
    crate::backend::d3d11::convert::dxgi_format(format).expect("the format has a DXGI mapping")
}

fn desc(dimensions: TextureDimensions, array_layers: u32) -> TextureDesc {
    TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 4,
        array_layers,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        sample_count: SampleCount::X1,
        dimensions,
        sharing_mode: SharingMode::Exclusive,
        queue_family_indices: Vec::new(),
    }
}

fn view(
    view_type: TextureViewType,
    base_mip: u32,
    mips: u32,
    base_layer: u32,
    layers: u32,
) -> TextureViewDesc {
    TextureViewDesc {
        format: None,
        view_type,
        aspects: crate::types::TextureAspectFlags::COLOR,
        base_mip_level: base_mip,
        mip_level_count: mips,
        base_array_layer: base_layer,
        array_layer_count: layers,
        ..Default::default()
    }
}

#[test]
fn zero_counts_resolve_to_the_rest_of_the_texture() {
    let texture = desc(TextureDimensions::D2, 4);
    let shape = shape_from_view(&texture, &view(TextureViewType::D2Array, 1, 0, 2, 0))
        .expect("a zero mip/layer count is the remainder convention");
    assert_eq!(shape.base_mip, 1);
    assert_eq!(shape.mip_levels, 3);
    assert_eq!(shape.base_layer, 2);
    assert_eq!(shape.layer_count, 2);
}

#[test]
fn a_cube_srv_is_the_cube_form_and_a_face_window_is_the_cube_array_form() {
    let cube = desc(TextureDimensions::Cube, 6);
    let whole = ViewShape::whole(&cube);
    let srv = srv_desc(&whole, dxgi(Format::RGBA8_UNORM)).expect("cube SRV");
    assert_eq!(srv.ViewDimension, D3D_SRV_DIMENSION_TEXTURECUBE);

    // A second cube starts at face six: First2DArrayFace names it and the
    // window is one cube, not six unrelated layers.
    let cubes = desc(TextureDimensions::Cube, 12);
    let face = shape_from_view(&cubes, &view(TextureViewType::CubeArray, 0, 1, 6, 6))
        .expect("a second cube window");
    let srv = srv_desc(&face, dxgi(Format::RGBA8_UNORM)).expect("cube-array SRV");
    assert_eq!(srv.ViewDimension, D3D_SRV_DIMENSION_TEXTURECUBEARRAY);
    let anonymous = unsafe { srv.Anonymous.TextureCubeArray };
    assert_eq!(anonymous.First2DArrayFace, 6);
    assert_eq!(anonymous.NumCubes, 1);
}

#[test]
fn a_single_2d_layer_at_a_nonzero_base_still_uses_the_array_form() {
    let texture = desc(TextureDimensions::D2, 8);
    // The non-array form has no FirstArraySlice: a D2 view of layer 5 read
    // layer 0 before the window decided the form.
    let shape = shape_from_view(&texture, &view(TextureViewType::D2, 0, 1, 5, 1))
        .expect("a per-layer 2D view");
    let srv = srv_desc(&shape, dxgi(Format::RGBA8_UNORM)).expect("2D array SRV");
    assert_eq!(srv.ViewDimension, D3D_SRV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { srv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 5);
    assert_eq!(anonymous.ArraySize, 1);
    assert_eq!(anonymous.MostDetailedMip, 0);
    assert_eq!(anonymous.MipLevels, 1);
}

#[test]
fn a_mip_window_names_its_first_mip_and_count() {
    let texture = desc(TextureDimensions::D2, 1);
    let shape = shape_from_view(&texture, &view(TextureViewType::D2, 2, 2, 0, 1))
        .expect("a per-mip 2D view");
    let srv = srv_desc(&shape, dxgi(Format::RGBA8_UNORM)).expect("2D SRV");
    assert_eq!(srv.ViewDimension, D3D_SRV_DIMENSION_TEXTURE2D);
    let anonymous = unsafe { srv.Anonymous.Texture2D };
    assert_eq!(anonymous.MostDetailedMip, 2);
    assert_eq!(anonymous.MipLevels, 2);
}

#[test]
fn attachment_mip_and_layer_are_relative_to_the_view_window() {
    let texture = desc(TextureDimensions::D2, 8);
    let shape = shape_from_view(&texture, &view(TextureViewType::D2, 1, 2, 4, 4))
        .expect("a windowed 2D view");
    let rtv = rtv_desc(&shape, dxgi(Format::RGBA8_UNORM), 1, 2).expect("attachment RTV");
    assert_eq!(rtv.ViewDimension, D3D11_RTV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { rtv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.MipSlice, 2, "base mip 1 + attachment mip 1");
    assert_eq!(anonymous.FirstArraySlice, 6, "base layer 4 + attachment 2");
    assert_eq!(anonymous.ArraySize, 1);

    // Outside the view's window is refused, not clamped onto another mip.
    assert!(rtv_desc(&shape, dxgi(Format::RGBA8_UNORM), 2, 0).is_err());
    assert!(rtv_desc(&shape, dxgi(Format::RGBA8_UNORM), 0, 4).is_err());
}

#[test]
fn a_plain_render_target_keeps_the_non_array_form() {
    let texture = desc(TextureDimensions::D2, 1);
    let shape = ViewShape::whole(&texture);
    let rtv = rtv_desc(&shape, dxgi(Format::RGBA8_UNORM), 0, 0).expect("plain RTV");
    assert_eq!(rtv.ViewDimension, D3D11_RTV_DIMENSION_TEXTURE2D);
}

#[test]
fn a_depth_view_reads_one_face_through_the_array_form() {
    let texture = desc(TextureDimensions::Cube, 6);
    let shape = shape_from_view(&texture, &view(TextureViewType::Cube, 0, 1, 0, 6))
        .expect("a cube depth view");
    let dsv = dsv_desc(&shape, dxgi(Format::D32_SFLOAT), 0, 3).expect("per-face DSV");
    assert_eq!(dsv.ViewDimension, D3D11_DSV_DIMENSION_TEXTURE2DARRAY);
    let anonymous = unsafe { dsv.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 3);
    assert_eq!(anonymous.ArraySize, 1);
}

#[test]
fn a_3d_attachment_writes_one_depth_slice() {
    let mut texture = desc(TextureDimensions::D3, 1);
    texture.depth = 16;
    let shape = ViewShape::whole(&texture);
    let rtv = rtv_desc(&shape, dxgi(Format::RGBA8_UNORM), 0, 5).expect("3D RTV");
    assert_eq!(rtv.ViewDimension, D3D11_RTV_DIMENSION_TEXTURE3D);
    let anonymous = unsafe { rtv.Anonymous.Texture3D };
    assert_eq!(anonymous.FirstWSlice, 5);
    assert_eq!(anonymous.WSize, 1);
}

#[test]
fn a_cube_uav_is_a_2d_array_because_d3d11_has_no_cube_uav() {
    let texture = desc(TextureDimensions::Cube, 6);
    let shape = ViewShape::whole(&texture);
    let uav = uav_desc(&shape, dxgi(Format::RGBA8_UNORM)).expect("cube UAV as 2D array");
    assert_eq!(
        uav.ViewDimension,
        windows::Win32::Graphics::Direct3D11::D3D11_UAV_DIMENSION_TEXTURE2DARRAY
    );
    let anonymous = unsafe { uav.Anonymous.Texture2DArray };
    assert_eq!(anonymous.FirstArraySlice, 0);
    assert_eq!(anonymous.ArraySize, 6);
}

#[test]
fn an_incompatible_view_type_is_refused() {
    let texture = desc(TextureDimensions::D2, 1);
    assert!(shape_from_view(&texture, &view(TextureViewType::D1, 0, 1, 0, 1)).is_err());
    assert!(shape_from_view(&texture, &view(TextureViewType::D3, 0, 1, 0, 1)).is_err());
    // A cube view must read whole six-face groups.
    let cube = desc(TextureDimensions::Cube, 6);
    assert!(shape_from_view(&cube, &view(TextureViewType::Cube, 0, 1, 0, 3)).is_err());
}
