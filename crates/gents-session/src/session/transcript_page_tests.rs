use super::*;
use gents_lean_vocab::families;

#[test]
fn a_page_starts_where_lean_decides() {
    families::session_history_paging_starts::replay(|i| {
        let at = start(
            i.cursor.as_ref().map(|at| Position {
                sequence: at.sequence as u32,
                offset: at.offset as usize,
            }),
            i.from_sequence.map(|from| from as u32),
        );
        families::session_history_paging_starts::Position {
            sequence: at.sequence.into(),
            offset: at.offset as u64,
        }
    });
}

#[test]
fn reading_continues_where_lean_decides() {
    families::session_history_paging_nexts::replay(|i| {
        let after = next(
            Position {
                sequence: i.read.sequence as u32,
                offset: i.read.offset as usize,
            },
            i.length as usize,
            i.part as usize,
        );
        families::session_history_paging_nexts::Position {
            sequence: after.sequence.into(),
            offset: after.offset as u64,
        }
    });
}

#[test]
fn a_second_bounds_every_stored_form_of_its_times() {
    let bound = second(
        time("since", Some(&"2026-11-01T12:20:00.7+02:00".into()))
            .unwrap()
            .unwrap(),
    );
    for inside in ["Z", ".000Z", ".250Z", "+00:00", ".999999999+00:00"] {
        assert!(format!("2026-11-01T10:20:00{inside}") >= bound);
        assert!(format!("2026-11-01T10:19:59{inside}") < bound);
    }
}
