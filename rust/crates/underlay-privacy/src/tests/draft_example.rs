Tables {
    part: "product",
    classes: vec![
        Class {
            tables: vec![Table::new("acme.known", LeadsTo::Unsorted)
                .columns("extra", Kind::Unsorted)
                .columns_only()],
            ..Class::unsorted("acme.known")
        },
        Class {
            views: vec!["acme.names"],
            ..Class::unsorted("acme.names")
        },
        Class {
            tables: vec![Table::new("acme.note", LeadsTo::Unsorted)
                .columns("id", Kind::Unsorted)
                .columns("email", Kind::Unsorted)
                .delete_trigger("note_audit")],
            ..Class::unsorted("acme.note")
        },
    ],
    ..Tables::default()
}
