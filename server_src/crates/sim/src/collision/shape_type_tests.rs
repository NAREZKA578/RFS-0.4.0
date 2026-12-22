use super::*;

/// Bug №726: the retired discriminants (3..=5 — Cylinder, ConvexHull,
/// TriangleMesh) must refuse deserialization. They once existed on the
/// wire, so a serialized shape with one of them has to fail loudly, not
/// reattach to whatever variant is added next.
#[test]
fn a_retired_discriminant_refuses_to_deserialize() {
    for retired in ["3", "4", "5"] {
        assert!(
            serde_json::from_str::<CollisionShapeType>(retired).is_err(),
            "discriminant {retired} deserialized — the slot came back to life"
        );
    }
    for retired in ["\"Cylinder\"", "\"ConvexHull\"", "\"TriangleMesh\""] {
        assert!(
            serde_json::from_str::<CollisionShapeType>(retired).is_err(),
            "the variant name {retired} deserialized"
        );
    }
    // The live ones stay usable by their wire (name) form.
    assert_eq!(
        serde_json::from_str::<CollisionShapeType>("\"Box\"").expect("Box"),
        CollisionShapeType::Box
    );
    assert_eq!(
        serde_json::from_str::<CollisionShapeType>("\"Sphere\"").expect("Sphere"),
        CollisionShapeType::Sphere
    );
    assert_eq!(
        serde_json::from_str::<CollisionShapeType>("\"Capsule\"").expect("Capsule"),
        CollisionShapeType::Capsule
    );
}
