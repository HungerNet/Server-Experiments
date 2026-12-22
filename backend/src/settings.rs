use serde::{Deserialize, Serialize};
use shared::extensions::settings::{
    ExtensionSettings, SettingsDeserializeExt,
    SettingsDeserializer as ExtensionSettingsValueDeserializer, SettingsSerializeExt,
    SettingsSerializer,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ExperimentSettings {
    /// How many experiments may exist at the same time, across every node.
    pub max_experiments: u32,
    /// Days until a new experiment is stopped, 0 disables expiry by default.
    pub default_expiry_days: u32,
    /// Share of a node's disk that has to stay free after a copy.
    pub disk_reserve_percent: u32,
}

impl Default for ExperimentSettings {
    fn default() -> Self {
        Self {
            max_experiments: 5,
            default_expiry_days: 7,
            disk_reserve_percent: 10,
        }
    }
}

impl ExperimentSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=100).contains(&self.max_experiments) {
            return Err("the experiment limit must be between 1 and 100");
        }
        if self.default_expiry_days > 365 {
            return Err("the default expiry must be at most 365 days");
        }
        if self.disk_reserve_percent > 90 {
            return Err("the disk reserve must be at most 90 percent");
        }

        Ok(())
    }
}

#[async_trait::async_trait]
impl SettingsSerializeExt for ExperimentSettings {
    async fn serialize(
        &self,
        serializer: SettingsSerializer,
    ) -> Result<SettingsSerializer, anyhow::Error> {
        Ok(serializer.write_serde_setting("config", self)?)
    }
}

#[derive(Default)]
pub struct ExperimentSettingsDeserializer;

#[async_trait::async_trait]
impl SettingsDeserializeExt for ExperimentSettingsDeserializer {
    async fn deserialize_boxed(
        &self,
        deserializer: ExtensionSettingsValueDeserializer<'_>,
    ) -> Result<ExtensionSettings, anyhow::Error> {
        // The panel skips an extension whose settings fail to load, so fall back to the defaults.
        let settings = deserializer
            .read_raw_setting("config")
            .and_then(|raw| {
                serde_json::from_str::<ExperimentSettings>(raw)
                    .inspect_err(|error| {
                        tracing::error!(
                            "stored Server Experiments settings are unreadable: {error}"
                        )
                    })
                    .ok()
            })
            .filter(|settings| settings.validate().is_ok())
            .unwrap_or_default();

        Ok(Box::new(settings))
    }
}
