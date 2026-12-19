use underlay_core::query::{FieldMapping, FilterField, FilterOperator, WhereBuilder};
use underlay_core::Uuid;
use underlay_testing::TestDb;

async fn query_names(pool: &sqlx::PgPool, builder: WhereBuilder) -> Vec<String> {
    let (where_clause, values) = builder.build_with_where();
    let sql = format!("SELECT name FROM filter_test_items {where_clause} ORDER BY name ASC");
    let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql));
    for value in values {
        query = query.bind(value);
    }
    query.fetch_all(pool).await.expect("execute filtered query")
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn expression_filters_and_fail_closed_mappings_against_postgres() {
    let db = TestDb::new().await;
    let pool = db.pool();

    sqlx::query(
        r#"
        CREATE TABLE filter_test_items (
            id uuid PRIMARY KEY,
            name text NOT NULL,
            email text NOT NULL,
            category_id uuid NOT NULL,
            status text NOT NULL
        )
        "#,
    )
    .execute(pool)
    .await
    .expect("create filter_test_items");

    let cat_alpha = Uuid::new_v7();
    let cat_beta = Uuid::new_v7();

    for (name, email, cat, status) in [
        ("Alice Smith", "alice@acme.test", cat_alpha, "active"),
        ("Bob Jones", "bob@acme.test", cat_alpha, "archived"),
        ("Cara Lee", "cara@other.test", cat_beta, "active"),
    ] {
        sqlx::query(
            "INSERT INTO filter_test_items (id, name, email, category_id, status) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::new_v7().into_inner())
        .bind(name)
        .bind(email)
        .bind(cat.into_inner())
        .bind(status)
        .execute(pool)
        .await
        .expect("insert item");
    }

    let mapping = FieldMapping::new()
        .map("status", "status")
        .filter_expr("search", "COALESCE(name, '') || ' ' || COALESCE(email, '')")
        .filter_expr("categoryId", "category_id::text")
        .filter_only("invalidDeclared", "category_id::text");

    // 1. Expression search filter matches only matching rows, and 0 for no-match.
    let mut search_hit = WhereBuilder::new(1);
    assert!(search_hit.add_mapped_filter(
        &FilterField::new("search", FilterOperator::Like, "%alice@acme%"),
        &mapping,
    ));
    assert_eq!(query_names(pool, search_hit).await, vec!["Alice Smith"]);

    let mut search_miss = WhereBuilder::new(1);
    assert!(search_miss.add_mapped_filter(
        &FilterField::new("search", FilterOperator::Like, "%no-such-user%"),
        &mapping,
    ));
    assert!(query_names(pool, search_miss).await.is_empty());

    // 2. Cast expression filter matches only the requested category.
    let mut cast_filter = WhereBuilder::new(1);
    assert!(cast_filter.add_mapped_filter(
        &FilterField::eq("categoryId", cat_beta.to_string()),
        &mapping,
    ));
    assert_eq!(query_names(pool, cast_filter).await, vec!["Cara Lee"]);

    // 3. Combined plain + expression + cast filters return the exact intersection.
    let mut combined = WhereBuilder::new(1);
    assert!(combined.add_mapped_filter(&FilterField::eq("status", "active"), &mapping));
    assert!(combined.add_mapped_filter(
        &FilterField::new("search", FilterOperator::Like, "%acme.test%"),
        &mapping,
    ));
    assert!(combined.add_mapped_filter(
        &FilterField::eq("categoryId", cat_alpha.to_string()),
        &mapping,
    ));
    assert_eq!(query_names(pool, combined).await, vec!["Alice Smith"]);

    // 4. Invalid declared filter fails closed (returns 0 rows, never unfiltered rows).
    let mut invalid = WhereBuilder::new(1);
    assert!(!invalid.add_mapped_filter(
        &FilterField::eq("invalidDeclared", cat_alpha.to_string()),
        &mapping,
    ));
    assert!(invalid.has_invalid_filters());
    assert!(query_names(pool, invalid).await.is_empty());

    // 5. Undeclared client field is ignored (preserves existing behavior).
    let mut undeclared = WhereBuilder::new(1);
    assert!(!undeclared.add_mapped_filter(&FilterField::eq("notDeclared", "anything"), &mapping));
    assert!(!undeclared.has_invalid_filters());
    assert_eq!(
        query_names(pool, undeclared).await,
        vec!["Alice Smith", "Bob Jones", "Cara Lee"]
    );

    // 6. Injection attempt in bound value never widens results.
    let mut injection = WhereBuilder::new(1);
    assert!(injection.add_mapped_filter(
        &FilterField::new("search", FilterOperator::Like, "' OR 1=1 --"),
        &mapping,
    ));
    assert!(query_names(pool, injection).await.is_empty());
}
