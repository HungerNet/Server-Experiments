use shared::{
    State,
    extensions::{
        ConstructedExtension, Extension, ExtensionRouteBuilder, distr::MetadataToml,
        settings::ExtensionSettingsDeserializer,
    },
};
use std::sync::Arc;

mod address;
mod apply;
mod compare;
mod console;
mod diff;
mod experiment;
mod jobs;
mod merge;
mod node;
mod options;
mod results;
mod review;
mod routes;
mod runs;
mod settings;

const PACKAGE_NAME: &str = "dev.hungernet.serverexperiments";
/// Marks the servers of experiments, and names the experiment they belong to.
const LABEL: &str = "dev.hungernet.serverexperiments.experiment";

#[derive(Default)]
pub struct ExtensionStruct;

#[async_trait::async_trait]
impl Extension for ExtensionStruct {
    async fn initialize_router(
        &mut self,
        state: State,
        builder: ExtensionRouteBuilder,
    ) -> ExtensionRouteBuilder {
        review::set_fingerprint_key(&state.env.app_encryption_key);
        builder.add_admin_api_router(|router| {
            router.nest(&format!("/extensions/{PACKAGE_NAME}"), routes::router())
        })
    }

    async fn initialize_background_tasks(
        &mut self,
        state: State,
        builder: shared::extensions::background_tasks::BackgroundTaskBuilder,
    ) -> shared::extensions::background_tasks::BackgroundTaskBuilder {
        review::set_fingerprint_key(&state.env.app_encryption_key);
        builder
            .add_task("server_experiments_sweep", |state| async move {
                jobs::sweep_forever(state).await
            })
            .await;

        builder
    }

    async fn settings_deserializer(&self, _state: State) -> ExtensionSettingsDeserializer {
        Arc::new(settings::ExperimentSettingsDeserializer)
    }
}

pub fn list() -> Vec<ConstructedExtension> {
    vec![ConstructedExtension {
        metadata_toml: MetadataToml {
            package_name: PACKAGE_NAME.into(),
            name: "Server Experiments".into(),
            panel_version: semver::VersionReq::parse(">=1.2.11, <1.3.0")
                .expect("the panel version requirement is valid"),
            license_text: None,
        },
        package_name: PACKAGE_NAME,
        description: "Creates isolated experimental copies of game servers for testing mods, configs, and worlds.",
        authors: &["HungerNet"],
        version: semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("the package version is valid"),
        extension: Arc::new(ExtensionStruct),
    }]
}
