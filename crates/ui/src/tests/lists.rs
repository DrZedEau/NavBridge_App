use crate::render::update_list;
use slint::{Model, ModelRc};

fn rows(list: &ModelRc<i32>) -> Vec<i32> {
    list.iter().collect()
}

#[test]
fn a_list_keeps_its_model_from_one_render_to_the_next() {
    // Before the first render, the window's list is not one to change.
    let list = update_list(&ModelRc::default(), vec![1, 2, 3]).expect("a new model");
    assert_eq!(rows(&list), [1, 2, 3]);

    // Then the same model shows each render's rows, longer or shorter.
    assert!(update_list(&list, vec![1, 5, 3, 4]).is_none());
    assert_eq!(rows(&list), [1, 5, 3, 4]);
    assert!(update_list(&list, vec![6]).is_none());
    assert_eq!(rows(&list), [6]);
    assert!(update_list(&list, vec![]).is_none());
    assert_eq!(rows(&list), [] as [i32; 0]);
    assert!(update_list(&list, vec![7, 8]).is_none());
    assert_eq!(rows(&list), [7, 8]);
}
