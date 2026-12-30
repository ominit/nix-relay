use std::rc::Rc;

use color_eyre::eyre::{Result, ensure};

use super::{Patterns, Pos};

#[test]
fn split_compares_alternatives_but_commits_to_a_successful_quantifier() -> Result<()> {
    let cache = Patterns::default();
    let pattern = cache.get(b"(a|aa)(a?)", Pos::NONE)?;
    let mut matcher = pattern.matcher();
    ensure!(matcher.find(b"zaaa", 0, false) == Some((1, 4)));
    ensure!(matcher.captures().eq([Some(1..3), Some(3..4)]));
    ensure!(matcher.find(b"aa", 0, true) == Some((0, 2)));
    ensure!(matcher.captures().eq([Some(0..1), Some(1..2)]));

    let pattern = cache.get(b"(a)?(ab)*", Pos::NONE)?;
    let mut matcher = pattern.matcher();
    ensure!(matcher.find(b"ab", 0, false) == Some((0, 1)));
    ensure!(matcher.captures().eq([Some(0..1), None]));
    ensure!(matcher.find(b"ab", 0, true) == Some((0, 2)));
    ensure!(matcher.captures().eq([None, Some(0..2)]));
    Ok(())
}

#[test]
fn a_final_empty_iteration_keeps_earlier_nested_captures() -> Result<()> {
    let pattern = Patterns::default().get(b"((a)?)*", Pos::NONE)?;
    let mut matcher = pattern.matcher();
    ensure!(matcher.find(b"aa", 0, true) == Some((0, 2)));
    ensure!(matcher.captures().eq([Some(2..2), Some(1..2)]));
    ensure!(matcher.find(b"aa", 2, false) == Some((2, 2)));
    ensure!(matcher.captures().eq([Some(2..2), None]));
    Ok(())
}

#[test]
fn anchors_and_classes_work_on_the_original_bytes() -> Result<()> {
    let cache = Patterns::default();
    let pattern = cache.get(b"(^.)|([[:alpha:]])|($)", Pos::NONE)?;
    let mut matcher = pattern.matcher();
    let input = b"\xff\xfea";
    ensure!(matcher.find(input, 0, false) == Some((0, 1)));
    ensure!(matcher.find(input, 1, false) == Some((2, 3)));
    ensure!(matcher.captures().eq([None, Some(2..3), None]));
    ensure!(matcher.find(input, 3, false) == Some((3, 3)));
    ensure!(matcher.captures().eq([None, None, Some(3..3)]));
    Ok(())
}

#[test]
fn ambiguous_repetitions_do_not_revisit_every_partition() -> Result<()> {
    let cache = Patterns::default();
    let pattern = cache.get(b"(a|aa)*b", Pos::NONE)?;
    ensure!(Rc::ptr_eq(&pattern, &cache.get(b"(a|aa)*b", Pos::NONE)?));
    ensure!(pattern.matcher().find(&[b'a'; 1024], 0, false).is_none());
    let nested = format!("{}a?{}b", "(".repeat(64), ")*".repeat(64));
    let cache = Patterns::default();
    let pattern = cache.get(nested.as_bytes(), Pos::NONE)?;
    ensure!(pattern.matcher().find(b"a", 0, true).is_none());
    Ok(())
}
