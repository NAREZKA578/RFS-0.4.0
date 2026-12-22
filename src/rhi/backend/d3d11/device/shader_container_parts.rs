use super::shaders::container_has_part;

/// A minimal container: header with one part, whose name sits at its
/// recorded offset.
fn container(part: &[u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"DXBC");
    bytes.extend_from_slice(&[0u8; 16]); // checksum
    bytes.extend_from_slice(&1u32.to_le_bytes()); // version
    bytes.extend_from_slice(&0u32.to_le_bytes()); // total size (unused)
    bytes.extend_from_slice(&1u32.to_le_bytes()); // part count
    bytes.extend_from_slice(&36u32.to_le_bytes()); // the one part's offset
    bytes.extend_from_slice(part); // the part name at offset 36
    bytes
}

#[test]
fn a_part_is_found_by_its_name() {
    assert!(container_has_part(&container(b"DXIL"), b"DXIL"));
    assert!(!container_has_part(&container(b"DXIL"), b"SHDR"));
}

/// Random bytecode that happens to contain the four letters is not a
/// part: only the header's table is read.
#[test]
fn a_name_in_the_body_is_not_a_part() {
    let mut bytes = container(b"SHDR");
    bytes.extend_from_slice(b"DXIL");
    assert!(!container_has_part(&bytes, b"DXIL"));
}

#[test]
fn garbage_is_not_a_container() {
    assert!(!container_has_part(b"DXBC", b"DXIL"));
    assert!(!container_has_part(&[], b"DXIL"));
}
