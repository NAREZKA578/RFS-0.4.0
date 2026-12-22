//! Compute root tables are addressed by the set's original index.
//!
//! The dispatch used to bind `tables` in order, so an empty descriptor set
//! (one that uses neither heap) shifted every later table onto the previous
//! set's root parameter.

use super::super::descriptor::DescriptorKind;
use super::commands::root_table_plan;

#[test]
fn an_empty_set_leaves_a_hole_instead_of_shifting_the_rest() {
    let plan = root_table_plan(&[
        Some((DescriptorKind::CbvSrvUav, 10)),
        None,
        Some((DescriptorKind::Sampler, 20)),
    ]);
    assert_eq!(
        plan,
        vec![
            (0, (DescriptorKind::CbvSrvUav, 10), 0),
            (2, (DescriptorKind::Sampler, 20), 2),
        ],
        "the third set binds parameter 2, not parameter 1"
    );
}

#[test]
fn a_leading_empty_set_leaves_parameter_zero_unbound() {
    let plan = root_table_plan(&[None, Some((DescriptorKind::CbvSrvUav, 7))]);
    assert_eq!(plan, vec![(1, (DescriptorKind::CbvSrvUav, 7), 1)]);
}
