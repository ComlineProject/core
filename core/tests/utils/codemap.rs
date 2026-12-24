use comline_core::utils::codemap::*;

#[test]
fn insert_a_file_into_a_codemap() {
    let mut map = CodeMap::new();
    let filename = "foo.rs";
    let content = "Hello World!";

    assert_eq!(map.files().len(), 0);
    let fm = map.insert_file(filename, content);

    assert_eq!(fm.filename(), filename);
    assert_eq!(fm.contents(), content);
    assert_eq!(map.files().len(), 1);
}
