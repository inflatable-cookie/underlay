use super::*;
use std::collections::HashMap;

#[test]
fn strict_http_query_rejects_unsupported_directions_and_operators() {
    for (raw, code) in [
        ("sort=title:sideways", "validation.invalid_sort_direction"),
        (
            "filter[weight][regex]=10",
            "validation.invalid_filter_operator",
        ),
    ] {
        for error in [
            QueryParams::from_query_string_strict(raw).unwrap_err(),
            ListQueryParams::from_query_string_strict(raw).unwrap_err(),
        ] {
            let error = crate::ApiError::from(error);
            assert_eq!(error.status, http::StatusCode::BAD_REQUEST);
            assert_eq!(error.err.code, code);
        }
    }

    let lenient: QueryParams =
        serde_urlencoded::from_str("sort=title:sideways&filter[weight][regex]=10").unwrap();
    assert_eq!(lenient.sort_fields(), &[SortField::asc("title")]);
    assert_eq!(
        lenient.filter_fields(),
        vec![FilterField::eq("weight", "10")]
    );

    let strict = ListQueryParams::from_query_string_strict("sort=title,weight:DESC&filter%5Bweight%5D%5B%3E%3D%5D=10&filter[status]=live&page=3&limit=5&variant=active&search=alpha").unwrap();
    assert_eq!(
        strict.sort_fields(),
        &[SortField::asc("title"), SortField::desc("weight")]
    );
    assert_eq!(
        strict.filter_fields(),
        vec![
            FilterField::eq("status", "live"),
            FilterField::new("weight", FilterOperator::Gte, "10")
        ]
    );
    assert_eq!(strict.offset_i64(), 10);
    assert_eq!(strict.variant.as_deref(), Some("active"));
    assert_eq!(strict.search_term(), Some("alpha"));
}

#[test]
fn checked_http_sort_uses_the_where_builders_identifier_rules() {
    let query =
        ListQueryParams::from_query_string_strict("sort=title,weight:desc,computed,quoted,missing")
            .unwrap();
    let mapping = HashMap::from([
        ("title", "m.title"),
        ("weight", "weight"),
        ("computed", "lower(m.title)"),
        ("quoted", "\"title\""),
    ]);
    assert_eq!(
        query.sql_order_by_checked(&mapping),
        "m.title ASC, weight DESC"
    );
    assert_eq!(
        query.sql_order_by(&mapping),
        "m.title ASC, weight DESC, lower(m.title) ASC, \"title\" ASC"
    );
}

#[test]
fn test_sort_direction_sql() {
    assert_eq!(SortDirection::Asc.sql(), "ASC");
    assert_eq!(SortDirection::Desc.sql(), "DESC");
}

#[test]
fn test_sort_direction_parse() {
    assert_eq!("asc".parse::<SortDirection>().unwrap(), SortDirection::Asc);
    assert_eq!(
        "desc".parse::<SortDirection>().unwrap(),
        SortDirection::Desc
    );
    assert_eq!("ASC".parse::<SortDirection>().unwrap(), SortDirection::Asc);
    assert_eq!(
        "DESC".parse::<SortDirection>().unwrap(),
        SortDirection::Desc
    );
    assert!("invalid".parse::<SortDirection>().is_err());
}

#[test]
fn test_parse_sort_string() {
    let sorts = parse_sort_string("title:asc,createdAt:desc");
    assert_eq!(sorts.len(), 2);
    assert_eq!(sorts[0].field, "title");
    assert_eq!(sorts[0].direction, SortDirection::Asc);
    assert_eq!(sorts[1].field, "createdAt");
    assert_eq!(sorts[1].direction, SortDirection::Desc);
}

#[test]
fn test_parse_sort_string_no_direction() {
    let sorts = parse_sort_string("title,name");
    assert_eq!(sorts.len(), 2);
    assert_eq!(sorts[0].direction, SortDirection::Asc);
    assert_eq!(sorts[1].direction, SortDirection::Asc);
}

#[test]
fn test_parse_sort_string_empty() {
    let sorts = parse_sort_string("");
    assert!(sorts.is_empty());
}

#[test]
fn test_filter_operator_sql() {
    assert_eq!(FilterOperator::Eq.sql(), "=");
    assert_eq!(FilterOperator::Ne.sql(), "!=");
    assert_eq!(FilterOperator::Gt.sql(), ">");
    assert_eq!(FilterOperator::Gte.sql(), ">=");
    assert_eq!(FilterOperator::Lt.sql(), "<");
    assert_eq!(FilterOperator::Lte.sql(), "<=");
    assert_eq!(FilterOperator::Like.sql(), "ILIKE");
}

#[test]
fn test_filter_operator_parse() {
    assert_eq!("eq".parse::<FilterOperator>().unwrap(), FilterOperator::Eq);
    assert_eq!(
        "gte".parse::<FilterOperator>().unwrap(),
        FilterOperator::Gte
    );
    assert_eq!(
        "like".parse::<FilterOperator>().unwrap(),
        FilterOperator::Like
    );
}

#[test]
fn test_sql_order_by() {
    let params = QueryParams {
        sort: parse_sort_string("title:asc,weight:desc"),
        ..Default::default()
    };

    let mut field_map = HashMap::new();
    field_map.insert("title", "m.title");
    field_map.insert("weight", "m.weight");

    let clause = params.sql_order_by(&field_map);
    assert_eq!(clause, "m.title ASC, m.weight DESC");
}

#[test]
fn test_sql_order_by_unknown_field() {
    let params = QueryParams {
        sort: parse_sort_string("title:asc,unknown:desc"),
        ..Default::default()
    };

    let mut field_map = HashMap::new();
    field_map.insert("title", "m.title");

    let clause = params.sql_order_by(&field_map);
    assert_eq!(clause, "m.title ASC"); // unknown field is ignored
}

#[test]
fn test_where_builder() {
    let filters = vec![
        FilterField::eq("pathwayId", "abc123"),
        FilterField::new("weight", FilterOperator::Gte, "10"),
    ];

    let mut field_map = HashMap::new();
    field_map.insert("pathwayId", "m.pathway_id");
    field_map.insert("weight", "m.weight");

    let mut builder = WhereBuilder::new(1);
    for filter in &filters {
        builder.add_filter(filter, &field_map);
    }

    let (clause, values) = builder.build();
    assert_eq!(clause, "m.pathway_id = $1 AND m.weight >= $2");
    assert_eq!(values, vec!["abc123", "10"]);
}

#[test]
fn test_where_builder_with_where() {
    let filters = vec![FilterField::eq("status", "active")];

    let mut field_map = HashMap::new();
    field_map.insert("status", "m.status");

    let mut builder = WhereBuilder::new(1);
    for filter in &filters {
        builder.add_filter(filter, &field_map);
    }

    let (clause, _) = builder.build_with_where();
    assert_eq!(clause, "WHERE m.status = $1");
}

#[test]
fn test_where_builder_empty() {
    let builder = WhereBuilder::new(1);
    let (clause, values) = builder.build_with_where();
    assert_eq!(clause, "");
    assert!(values.is_empty());
}

#[test]
fn test_query_params_serde_urlencoded() {
    // Test that QueryParams can be deserialized from URL query string format
    let query_string = "sort=title%3Aasc%2Cweight%3Adesc";
    let params: QueryParams = serde_urlencoded::from_str(query_string).unwrap();

    assert_eq!(params.sort.len(), 2);
    assert_eq!(params.sort[0].field, "title");
    assert_eq!(params.sort[0].direction, SortDirection::Asc);
    assert_eq!(params.sort[1].field, "weight");
    assert_eq!(params.sort[1].direction, SortDirection::Desc);
}

#[test]
fn test_query_params_serde_urlencoded_single_sort() {
    let query_string = "sort=weight%3Adesc";
    let params: QueryParams = serde_urlencoded::from_str(query_string).unwrap();

    assert_eq!(params.sort.len(), 1);
    assert_eq!(params.sort[0].field, "weight");
    assert_eq!(params.sort[0].direction, SortDirection::Desc);
}

#[test]
fn test_query_params_serde_urlencoded_empty() {
    let query_string = "";
    let params: QueryParams = serde_urlencoded::from_str(query_string).unwrap();

    assert!(params.sort.is_empty());
}

#[test]
fn test_query_params_serde_urlencoded_with_filter() {
    let query_string = "sort=title%3Aasc&filter%5BpathwayId%5D=abc123";
    let params: QueryParams = serde_urlencoded::from_str(query_string).unwrap();

    assert_eq!(params.sort.len(), 1);
    assert_eq!(params.sort[0].field, "title");

    let filters = params.filter_fields();
    assert_eq!(filters.len(), 1);
    assert_eq!(filters[0].field, "pathwayId");
    assert_eq!(filters[0].value, "abc123");
}

#[test]
fn test_query_params_serde_urlencoded_with_like_filter() {
    // filter[name][like]=%test%
    let query_string = "filter%5Bname%5D%5Blike%5D=%25test%25";
    let params: QueryParams = serde_urlencoded::from_str(query_string).unwrap();

    let filters = params.filter_fields();
    assert_eq!(filters.len(), 1);
    assert_eq!(filters[0].field, "name");
    assert_eq!(filters[0].operator, FilterOperator::Like);
    assert_eq!(filters[0].value, "%test%");
}

#[test]
fn test_field_mapping_map() {
    let mapping = FieldMapping::new()
        .map("title", "m.title")
        .map("isLive", "m.is_live");

    let sort = mapping.sort_map();
    assert_eq!(sort.get("title"), Some(&"m.title"));
    assert_eq!(sort.get("isLive"), Some(&"m.is_live"));

    let filter = mapping.filter_map();
    assert_eq!(filter.get("title"), Some(&"m.title"));
    assert_eq!(filter.get("isLive"), Some(&"m.is_live"));
}

#[test]
fn test_field_mapping_sort_only() {
    let mapping = FieldMapping::new()
        .map("title", "m.title")
        .sort_only("weight", "m.weight");

    let sort = mapping.sort_map();
    assert_eq!(sort.get("weight"), Some(&"m.weight"));

    let filter = mapping.filter_map();
    assert_eq!(filter.get("weight"), None);
    assert_eq!(filter.get("title"), Some(&"m.title"));
}

#[test]
fn test_field_mapping_filter_only() {
    let mapping = FieldMapping::new()
        .map("title", "m.title")
        .filter_only("pathwayId", "m.pathway_id");

    let sort = mapping.sort_map();
    assert_eq!(sort.get("pathwayId"), None);

    let filter = mapping.filter_map();
    assert_eq!(filter.get("pathwayId"), Some(&"m.pathway_id"));
}

#[test]
fn test_field_mapping_get() {
    let mapping = FieldMapping::new()
        .map("title", "m.title")
        .sort_only("weight", "m.weight")
        .filter_only("pathwayId", "m.pathway_id");

    assert_eq!(mapping.get_sort("title"), Some("m.title"));
    assert_eq!(mapping.get_sort("weight"), Some("m.weight"));
    assert_eq!(mapping.get_sort("pathwayId"), None);

    assert_eq!(mapping.get_filter("title"), Some("m.title"));
    assert_eq!(mapping.get_filter("weight"), None);
    assert_eq!(mapping.get_filter("pathwayId"), Some("m.pathway_id"));
}

#[test]
fn test_field_mapping_macro() {
    let mapping = crate::field_mapping! {
        "title" => "m.title",
        "slug" => "m.slug",
    };

    assert_eq!(mapping.get_sort("title"), Some("m.title"));
    assert_eq!(mapping.get_filter("slug"), Some("m.slug"));
}

#[test]
fn test_list_query_params_unified_extraction() {
    let params: ListQueryParams = serde_urlencoded::from_str(
        "page=2&limit=25&sort=title:asc&filter[status]=active&variant=live&search=hello%20world",
    )
    .unwrap();

    assert_eq!(params.pagination.page, 2);
    assert_eq!(params.pagination.limit, 25);
    assert_eq!(params.offset_i64(), 25);
    assert_eq!(params.variant.as_deref(), Some("live"));
    assert_eq!(params.search_term(), Some("hello world"));

    let filters = params.filter_fields();
    assert_eq!(filters.len(), 1);
    assert_eq!(filters[0].field, "status");
}

#[test]
fn test_list_query_params_defaults_and_clamp() {
    let params: ListQueryParams = serde_urlencoded::from_str("").unwrap();
    assert_eq!(params.pagination.page, 1);
    assert_eq!(params.pagination.limit, 20);
    assert!(params.variant.is_none());
    assert!(params.search_term().is_none());

    let params: ListQueryParams = serde_urlencoded::from_str("limit=500").unwrap();
    assert_eq!(params.clamped().pagination.limit, 100);
}

#[test]
fn test_list_query_params_search_term_trims() {
    let params: ListQueryParams = serde_urlencoded::from_str("search=%20%20").unwrap();
    assert!(params.search_term().is_none());
}

#[test]
fn test_query_params_filter_fields_order_is_deterministic() {
    let params: QueryParams =
        serde_urlencoded::from_str("filter[z]=1&filter[a]=2&filter[m][gte]=10&filter[b]=3")
            .unwrap();

    let filters = params.filter_fields();
    let summary: Vec<(&str, FilterOperator, &str)> = filters
        .iter()
        .map(|f| (f.field.as_str(), f.operator, f.value.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("a", FilterOperator::Eq, "2"),
            ("b", FilterOperator::Eq, "3"),
            ("m", FilterOperator::Gte, "10"),
            ("z", FilterOperator::Eq, "1"),
        ]
    );
}

#[test]
fn mapped_http_sort_supports_static_expressions_and_safe_fallback_on_invalid_column() {
    let mapping = FieldMapping::new()
        .map("title", "m.title")
        .sort_expr("displayName", "COALESCE(m.display_name, m.title)")
        .sort_only("broken", "m.title; DROP TABLE items");

    let expr_query =
        ListQueryParams::from_query_string_strict("sort=displayName:desc,title:asc").unwrap();
    assert_eq!(
        expr_query.sql_order_by_mapped_or(&mapping, "m.id ASC"),
        "(COALESCE(m.display_name, m.title)) DESC, m.title ASC"
    );

    // Invalid declared sort column is never interpolated and falls back to the safe default order.
    let invalid_query = ListQueryParams::from_query_string_strict("sort=broken:desc").unwrap();
    let order = invalid_query.sql_order_by_mapped_or(&mapping, "m.id ASC");
    assert_eq!(order, "m.id ASC");
    assert!(!order.contains("DROP TABLE"));

    // Undeclared client sort field also falls back to the default order.
    let undeclared_query = ListQueryParams::from_query_string_strict("sort=unknown:asc").unwrap();
    assert_eq!(
        undeclared_query.sql_order_by_mapped_or(&mapping, "m.id ASC"),
        "m.id ASC"
    );

    // Checked map helper also falls back cleanly.
    let checked_map = HashMap::from([("broken", "m.title; DROP TABLE items")]);
    assert_eq!(
        invalid_query.sql_order_by_checked_or(&checked_map, "m.id ASC"),
        "m.id ASC"
    );
}

#[cfg(feature = "tracing")]
#[test]
fn invalid_declared_sort_emits_diagnostic_and_uses_safe_default() {
    use std::io;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let buf = SharedBuf::default();
    let writer_buf = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer_buf.clone())
        .finish();

    let mapping = FieldMapping::new().sort_only("broken", "m.title; DROP TABLE items");
    let query = ListQueryParams::from_query_string_strict("sort=broken:desc").unwrap();

    let order = tracing::subscriber::with_default(subscriber, || {
        query.sql_order_by_mapped_or(&mapping, "m.id ASC")
    });
    assert_eq!(order, "m.id ASC");

    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("invalid declared sort mapping") && logs.contains("broken"),
        "expected invalid sort diagnostic in logs, got: {logs}"
    );
}

#[cfg(not(feature = "tracing"))]
#[test]
fn default_build_invalid_declared_sort_emits_diagnostic_and_uses_safe_default() {
    let _ = crate::query::params::test_sort_warnings::take();

    let mapping = FieldMapping::new().sort_only("broken", "m.title; DROP TABLE items");
    let query = ListQueryParams::from_query_string_strict("sort=broken:desc").unwrap();

    let order = query.sql_order_by_mapped_or(&mapping, "m.id ASC");
    assert_eq!(order, "m.id ASC");

    let warnings = crate::query::params::test_sort_warnings::take();
    assert!(
        warnings
            .iter()
            .any(|msg| msg.contains("invalid declared sort mapping") && msg.contains("broken")),
        "expected default-build invalid sort diagnostic, got: {warnings:?}"
    );

    let checked_map = HashMap::from([("broken", "m.title; DROP TABLE items")]);
    assert_eq!(
        query.sql_order_by_checked_or(&checked_map, "m.id ASC"),
        "m.id ASC"
    );
    let checked_warnings = crate::query::params::test_sort_warnings::take();
    assert!(
        checked_warnings
            .iter()
            .any(|msg| msg.contains("invalid declared sort mapping") && msg.contains("broken")),
        "expected default-build checked sort diagnostic, got: {checked_warnings:?}"
    );
}
