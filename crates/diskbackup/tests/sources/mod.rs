use std::path::Path;

pub fn home(base: &Path, path: &Path) -> olo_diskbackup::backup::Sources {
    let table = base.join("mountinfo");
    std::fs::write(&table, "").unwrap();
    olo_diskbackup::backup::Sources::new(&["~".into()], |_| path.to_owned()).with_table(table)
}
