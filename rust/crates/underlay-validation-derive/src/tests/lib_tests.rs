use super::impl_validate;
use syn::parse_quote;

fn normalize(tokens: proc_macro2::TokenStream) -> String {
    tokens
        .to_string()
        .split_whitespace()
        .collect::<String>()
        .to_lowercase()
}

#[test]
fn derive_rejects_enums() {
    let input: syn::DeriveInput = parse_quote! {
        enum Example {
            A
        }
    };

    let err = impl_validate(&input).expect_err("enums should be rejected");
    assert!(err.to_string().contains("structs, not enums"));
}

#[test]
fn derive_rejects_tuple_structs() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example(String);
    };

    let err = impl_validate(&input).expect_err("tuple structs should be rejected");
    assert!(err.to_string().contains("named fields"));
}

#[test]
fn derive_generates_email_and_length_validations() {
    let input: syn::DeriveInput = parse_quote! {
        struct CreateUser {
            #[validate(email, length(min = 3, max = 200))]
            email: String,
        }
    };

    let tokens = impl_validate(&input).expect("derive generation should succeed");
    let rendered = normalize(tokens);

    assert!(rendered.contains("impl::underlay_core::validation::validateforcreateuser"));
    assert!(rendered.contains("validators::email(&self.email)"));
    assert!(rendered.contains("validators::length(&self.email,some(3),some(200))"));
}

#[test]
fn derive_generates_nested_and_custom_validations() {
    let input: syn::DeriveInput = parse_quote! {
        struct Wrapper {
            #[validate(nested)]
            nested: Inner,
            #[validate(custom = "check_name")]
            name: String,
        }
    };

    let tokens = impl_validate(&input).expect("derive generation should succeed");
    let rendered = normalize(tokens);

    assert!(rendered.contains("validate::validate(&self.nested)"));
    assert!(rendered.contains("check_name(&self.name)"));
    assert!(rendered.contains("errors.merge_nested(\"nested\",nested_errors)"));
}

#[test]
fn derive_rejects_unknown_validator() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(nope)]
            value: String,
        }
    };

    let err = impl_validate(&input).expect_err("unknown validator should fail");
    assert!(err.to_string().contains("unknown validator"));
}

#[test]
fn derive_rejects_duplicate_length_min_bound() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(length(min = 1, min = 2))]
            value: String,
        }
    };

    let err = impl_validate(&input).expect_err("duplicate length min should fail");
    assert!(
        err.to_string()
            .contains("duplicate `min` bound in `length`"),
        "unexpected diagnostic: {err}"
    );
}

#[test]
fn derive_rejects_duplicate_length_max_bound() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(length(max = 1, max = 2))]
            value: String,
        }
    };

    let err = impl_validate(&input).expect_err("duplicate length max should fail");
    assert!(
        err.to_string()
            .contains("duplicate `max` bound in `length`"),
        "unexpected diagnostic: {err}"
    );
}

#[test]
fn derive_rejects_duplicate_range_bounds() {
    for attr in ["range(min = 1, min = 2)", "range(max = 1, max = 2)"] {
        let bound = if attr.contains("min") { "min" } else { "max" };
        let quoted_attr: proc_macro2::TokenStream = attr.parse().expect("attr should parse");
        let input: syn::DeriveInput = syn::parse_quote! {
            struct Example {
                #[validate(#quoted_attr)]
                value: i32,
            }
        };

        let err = impl_validate(&input).expect_err("duplicate range bound should fail");
        assert!(
            err.to_string()
                .contains(&format!("duplicate `{bound}` bound in `range`")),
            "unexpected diagnostic for {attr}: {err}"
        );
    }
}

#[test]
fn derive_rejects_duplicate_collection_length_bounds() {
    for (attr, bound) in [
        ("collection_length(min = 1, min = 2)", "min"),
        ("collection_length(max = 1, max = 2)", "max"),
    ] {
        let quoted_attr: proc_macro2::TokenStream = attr.parse().expect("attr should parse");
        let input: syn::DeriveInput = syn::parse_quote! {
            struct Example {
                #[validate(#quoted_attr)]
                value: Vec<String>,
            }
        };

        let err = impl_validate(&input).expect_err("duplicate collection_length bound should fail");
        assert!(
            err.to_string()
                .contains(&format!("duplicate `{bound}` bound in `collection_length`")),
            "unexpected diagnostic for {attr}: {err}"
        );
    }
}

#[test]
fn derive_wraps_option_fields_in_if_let_some() {
    let input: syn::DeriveInput = parse_quote! {
        struct UpdateUser {
            #[validate(email)]
            email: Option<String>,
            #[validate(range(min = 1, max = 10))]
            score: std::option::Option<i32>,
        }
    };

    let tokens = impl_validate(&input).expect("derive generation should succeed");
    let rendered = normalize(tokens);

    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.email"));
    assert!(rendered.contains("validators::email(__underlay_val)"));
    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.score"));
    assert!(rendered.contains("validators::range(*__underlay_val,some(1),some(10))"));
}

#[test]
fn derive_checks_none_when_option_field_has_required() {
    let input: syn::DeriveInput = parse_quote! {
        struct RequireOption {
            #[validate(required)]
            name: Option<String>,
        }
    };

    let tokens = impl_validate(&input).expect("derive generation should succeed");
    let rendered = normalize(tokens);

    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.name"));
    assert!(rendered.contains("validators::required(__underlay_val)"));
    assert!(rendered.contains("else{errors.add_field(\"name\""));
}

#[test]
fn required_on_string_emits_blank_check() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(required)]
            name: String,
        }
    };

    let rendered = normalize(impl_validate(&input).expect("derive should succeed"));
    assert!(rendered.contains("validators::required(&self.name)"));
}

#[test]
fn required_on_option_string_emits_presence_and_blank_check() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(required)]
            name: Option<String>,
        }
    };

    let rendered = normalize(impl_validate(&input).expect("derive should succeed"));
    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.name"));
    assert!(rendered.contains("validators::required(__underlay_val)"));
    assert!(rendered.contains("\"required\""));
}

#[test]
fn required_on_option_non_string_emits_presence_only() {
    let input: syn::DeriveInput = parse_quote! {
        struct Example {
            #[validate(required)]
            count: Option<i32>,
            #[validate(required)]
            id: Option<uuid::Uuid>,
        }
    };

    let rendered = normalize(impl_validate(&input).expect("derive should succeed"));
    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.count"));
    assert!(rendered.contains("ifletsome(ref__underlay_val)=self.id"));
    assert!(!rendered.contains("validators::required("));
    assert_eq!(rendered.matches("\"required\"").count(), 2);
}
