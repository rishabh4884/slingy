use super::*;

#[test]
fn exact_frames_are_bound_to_reviewed_names_and_the_granted_library() {
    let direct = b"IMP1\x01\0\x01\0\0\0\x05";
    assert_eq!(
        decode(direct, 2, false),
        Some(ImportFailure::Missing { index: 1, line: 5 })
    );
    assert_eq!(decode(direct, 1, false), None);
    for size in 0..direct.len() {
        assert_eq!(decode(&direct[..size], 2, true), None);
    }
    assert_eq!(decode(&[&direct[..], b"x"].concat(), 2, true), None);
    for (position, value) in [(3, b'2'), (4, 5), (5, 1), (7, 1), (10, 0)] {
        let mut bad = *direct;
        bad[position] = value;
        assert_eq!(decode(&bad, 2, true), None);
    }
    let wheel = b"IMP1\x04\0\x01\0\0\0\x01";
    assert_eq!(
        decode(wheel, 2, true),
        Some(ImportFailure::Dependency {
            index: 1,
            package: true,
            missing: Some(0)
        })
    );
    assert_eq!(decode(wheel, 2, false), None);
    assert_eq!(decode(b"IMP1\x03\0\x01\0\0\0\x03", 2, true), None);
    assert_eq!(
        decode(b"IMP1\x03\0\x01\0\0\0\x00", 2, true),
        Some(ImportFailure::Dependency {
            index: 1,
            package: false,
            missing: None
        })
    );
}

#[test]
fn only_a_completed_exception_exit_can_explain_a_failed_run() {
    let frame = b"IMP1\x02\0\0\0\0\0\x04";
    let hint = |cause, code| Failure::from_report(cause, code, frame, 1, false).import;
    assert_eq!(
        hint(WorkerError::Failed, Some(1)),
        Some(ImportFailure::Member { index: 0, line: 4 })
    );
    for code in [None, Some(0), Some(2), Some(127)] {
        assert_eq!(hint(WorkerError::Failed, code), None);
    }
    for cause in [
        WorkerError::Launch,
        WorkerError::Version,
        WorkerError::Pending,
        WorkerError::Cancelled,
        WorkerError::OutputLimit,
        WorkerError::TimedOut,
    ] {
        assert_eq!(hint(cause, Some(1)), None);
    }
}
