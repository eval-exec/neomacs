use super::{FontCatalog, FontCatalogChange, FontCatalogUpdate};

#[test]
fn catalog_advances_exactly_once_for_each_consumed_change() {
    let mut catalog = FontCatalog::default();
    let initial = catalog.generation();

    assert_eq!(
        catalog.observe(FontCatalogChange::Unchanged),
        FontCatalogUpdate::Unchanged(initial)
    );
    assert_eq!(
        catalog.observe(FontCatalogChange::Changed),
        FontCatalogUpdate::Advanced {
            previous: initial,
            current: initial.next(),
        }
    );
    assert_eq!(catalog.generation(), initial.next());
}
