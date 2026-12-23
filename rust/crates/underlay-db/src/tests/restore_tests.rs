use super::{BadRestoreNumber, RestoreNumber};

#[test]
fn any_difference_holds() {
    let second = RestoreNumber::new(2).unwrap();
    assert!(second.is_released(2) && second.was_raised());
    assert!(!second.is_released(1) && !second.is_released(3));
    assert!(RestoreNumber::default().is_released(0));
    assert!(!RestoreNumber::default().was_raised());
}

#[test]
fn settings_refuse_a_number_below_zero() {
    assert_eq!(RestoreNumber::new(-1), Err(BadRestoreNumber));
    let read = serde_json::from_str::<RestoreNumber>;
    assert_eq!(read("3").unwrap().get(), 3);
    assert!(read("-1").is_err());
}
