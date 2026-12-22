//! BUGS №758: the D3D12 input-signature reflection used to read a
//! `D3DGetInputSignatureBlob` blob's raw bytes as a descriptor array —
//! but the blob is a finished DXBC container (a 36-byte header and the
//! ISGN chunk with its string table), so `Register` read ASCII bytes
//! (`2104404263`, `1332475536`, …) and the shader-map named garbage
//! locations (the live symptom: a real draw pipeline was refused, then a
//! descriptor-table pipeline panicked the same way). The D3D11 sibling
//! got the mirrored contract at №759; the two backends keep one shape on
//! purpose.
//!
//! These contracts pin the honest reflection: true locations, no
//! system-value inputs, and refusals that name the shader's location.
use super::*;
use crate::backend::d3d11::compile::compile_hlsl;

const TWO_INPUT_VS: &[u8] = b"struct VSIn { float3 pos : TEXCOORD0; float4 col : TEXCOORD1; };\n\
     struct VOut { float4 pos : SV_Position; float4 col : COLOR0; };\n\
     VOut main(VSIn input) { VOut o = (VOut)0; o.pos = float4(input.pos, 1.0); \
     o.col = input.col; return o; }\n";

const VERTEX_ID_VS: &[u8] = b"struct VOut { float4 pos : SV_Position; };\n\
     VOut main(uint id : SV_VertexID) { \
     VOut o = (VOut)0; float2 xy = float2(id == 1 ? 3.0 : -1.0, id == 2 ? 3.0 : -1.0); \
     o.pos = float4(xy, 0.0, 1.0); return o; }\n";

fn two_location_input() -> crate::pipeline::graphics::VertexInputState {
    crate::pipeline::graphics::VertexInputState::from_formats(&[
        (0, crate::types::Format::R32G32B32_SFLOAT),
        (1, crate::types::Format::RGBA32_SFLOAT),
    ])
}

#[test]
fn a_spanning_signature_reflects_true_locations() {
    let code = match compile_hlsl(TWO_INPUT_VS, "main", "vs_5_0") {
        Ok(code) => code,
        Err(e) => panic!("compile: {e:?}"),
    };
    let (elements, reflector) =
        D3D12Device::vertex_input_elements(&code, &two_location_input()).unwrap();
    assert!(
        reflector.is_some(),
        "the elements borrow the reflection object's string table: the \
         reflector must come back so the pipeline creation keeps it \
         alive past the PSO build"
    );
    assert_eq!(
        elements.len(),
        2,
        "a two-input vertex shader reflects two elements, saw {elements:?}"
    );
    // TEXCOORD0 at offset 0 and TEXCOORD1 at offset 12 — the declared
    // attribute offsets of the pipeline's first binding.
    assert_eq!(elements[0].AlignedByteOffset, 0);
    assert_eq!(elements[1].AlignedByteOffset, 12);
    assert_eq!(elements[0].InputSlot, 0);
    assert_eq!(elements[1].InputSlot, 0);
}

#[test]
fn a_vertex_id_only_shader_reflects_no_inputs() {
    let code = match compile_hlsl(VERTEX_ID_VS, "main", "vs_5_0") {
        Ok(code) => code,
        Err(e) => panic!("compile: {e:?}"),
    };
    let (elements, reflector) =
        D3D12Device::vertex_input_elements(&code, &two_location_input()).unwrap();
    assert!(
        elements.is_empty(),
        "SV_VertexID-only shaders carry no vertex-buffer elements: the \
         system value occupies register 0 and must not swallow a real \
         attribute's location; saw {elements:?}"
    );
    assert!(
        reflector.is_some(),
        "empty still reflects through an object"
    );
}

#[test]
fn a_missing_attribute_names_the_true_location() {
    let code = match compile_hlsl(TWO_INPUT_VS, "main", "vs_5_0") {
        Ok(code) => code,
        Err(e) => panic!("compile: {e:?}"),
    };
    let result = D3D12Device::vertex_input_elements(
        &code,
        &crate::pipeline::graphics::VertexInputState::default(),
    );
    match result {
        Err(RhiError::PipelineCreationError(text)) => assert!(
            text.contains("location 0"),
            "the reflection must name the shader's first input location; \
             got {text:?} — garbage register words are the old blob-cast \
             bug (№758) back"
        ),
        other => panic!("a missing attribute must be a refusal, saw {other:?}"),
    }
}
