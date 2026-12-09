use underlay_db::field_mapping;

#[test]
fn field_mapping_macro_is_exported_at_db_root() {
    let mapping = field_mapping! {
        "title" => "m.title",
        "slug" => "m.slug",
    };

    assert_eq!(mapping.get_filter("title"), Some("m.title"));
    assert_eq!(mapping.get_sort("slug"), Some("m.slug"));
}

#[cfg(feature = "soft-delete")]
mod soft_delete_macros {
    use underlay_db::{impl_purge_single, impl_restore_single, impl_soft_deletable};

    struct SampleEntity;

    impl_soft_deletable!(SampleEntity, "public.sample_entity");

    impl SampleEntity {
        impl_restore_single!(restore_sample, "public.sample_entity");
        impl_purge_single!(purge_sample, "public.sample_entity");
    }

    #[test]
    fn soft_delete_macros_are_exported_at_db_root() {
        fn assert_soft_deletable<T: underlay_db::soft_delete::SoftDeletable>() {}
        assert_soft_deletable::<SampleEntity>();

        let _restore = SampleEntity::restore_sample;
        let _restore_in_tx = SampleEntity::restore_sample_in_tx;
        let _purge = SampleEntity::purge_sample;
        let _purge_in_tx = SampleEntity::purge_sample_in_tx;
    }
}
