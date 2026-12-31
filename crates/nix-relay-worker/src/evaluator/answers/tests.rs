use super::*;

#[test]
fn an_answer_is_remembered_for_its_question_only() {
    let directory = tempfile::tempdir().unwrap();
    let answers = Answers::new(directory.path().to_owned());
    assert_eq!(answers.get("first"), None);
    answers.remember("first", "old").unwrap();
    answers.remember("first", "new").unwrap();
    assert_eq!(answers.get("first").as_deref(), Some("new"));
    assert_eq!(answers.get("second"), None);
}
