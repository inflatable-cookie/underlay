//! A class that is renamed, split or moved keeps its holds, locks and steps.

use super::{decided, owned, register};
use crate::Register;

fn classes(names: &[&'static str]) -> Register {
    register(names.iter().map(|n| decided(n, owned("acme.a"))).collect())
}

fn names(register: &Register, class: &str) -> Vec<&'static str> {
    register.names_of(class).into_iter().collect()
}

#[test]
fn a_renamed_class_goes_by_both_names() {
    let register = classes(&["new"]).renamed("new", "old");
    assert_eq!(names(&register, "new"), ["new", "old"]);
    // The old name is no class of its own.
    assert!(names(&register, "old").is_empty());
}

#[test]
fn both_halves_of_a_split_class_go_by_the_old_name() {
    let register = classes(&["answers", "marks"])
        .renamed("answers", "work")
        .renamed("marks", "work");
    assert_eq!(names(&register, "answers"), ["answers", "work"]);
    assert_eq!(names(&register, "marks"), ["marks", "work"]);
}

#[test]
fn a_part_split_off_a_live_or_renamed_class_keeps_every_earlier_name() {
    let register = classes(&["work", "marks"])
        .renamed("marks", "work")
        .renamed("work", "tests");
    assert_eq!(names(&register, "marks"), ["marks", "tests", "work"]);
    assert_eq!(names(&register, "work"), ["tests", "work"]);
}

#[test]
fn two_classes_that_swapped_names_go_by_both() {
    let register = classes(&["a", "b"]).renamed("a", "b").renamed("b", "a");
    assert_eq!(names(&register, "a"), ["a", "b"]);
    assert_eq!(names(&register, "b"), ["a", "b"]);
}
