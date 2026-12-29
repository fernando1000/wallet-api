use utoipa::{
    Modify, OpenApi,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};

use super::{accounts, admin, auth, health, me, users};
use crate::domain::{Direction, Order};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Wallet API",
        description = "A wallet API in Rust: users, accounts and transfers."
    ),
    paths(
        health::health,
        health::ready,
        accounts::get_account,
        accounts::deposit,
        accounts::create_account,
        accounts::history,
        accounts::transfer,
        auth::register,
        auth::login,
        me::me,
        users::list_users,
        users::get_user,
        users::update_user,
        users::delete_user,
        admin::webhook_deliveries,
        admin::events,
        admin::rate_limit,
    ),
    components(schemas(Direction, Order)),
    modifiers(&BearerAuth)
)]
pub struct ApiDoc;

struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        let scheme = HttpBuilder::new()
            .scheme(HttpAuthScheme::Bearer)
            .bearer_format("JWT")
            .build();
        components.add_security_scheme("bearer", SecurityScheme::Http(scheme));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reference_resolves() {
        let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let text = doc.to_string();
        let schemas = &doc["components"]["schemas"];
        let missing: Vec<&str> = text
            .split("#/components/schemas/")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .filter(|name| schemas.get(name).is_none())
            .collect();
        assert!(missing.is_empty(), "missing schemas: {missing:?}");
    }
}
