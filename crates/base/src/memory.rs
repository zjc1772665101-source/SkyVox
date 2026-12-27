//! Session data has no serialization or persistence API. Preferences never enter the judge.
use crate::places;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

#[derive(Default)]
pub struct SessionContext {
    pub last_scroll: Option<(bool, f64)>,
    pub numbered_targets: Vec<String>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserPreferences {
    pub dictionary: BTreeMap<String, String>,
    pub language: Option<String>,
    pub hotwords: Vec<String>,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct RecipeKey {
    pub app_id: String,
    pub version: String,
    pub lang: String,
}
#[derive(Serialize, Deserialize)]
struct Recipe {
    key: RecipeKey,
    workflow: String,
    score: i32,
}
#[derive(Default, Serialize, Deserialize)]
pub struct AppRecipes(Vec<Recipe>);
impl AppRecipes {
    pub fn record(&mut self, key: RecipeKey, workflow: &str, success: bool) {
        if let Some(r) = self
            .0
            .iter_mut()
            .find(|r| r.key == key && r.workflow == workflow)
        {
            r.score = r.score.saturating_add(if success { 1 } else { -2 });
        } else if success {
            self.0.push(Recipe {
                key,
                workflow: workflow.into(),
                score: 1,
            })
        }
    }
    pub fn best(&self, key: &RecipeKey) -> Option<&str> {
        self.0
            .iter()
            .filter(|r| &r.key == key && r.score > 0)
            .max_by_key(|r| r.score)
            .map(|r| r.workflow.as_str())
    }
}
macro_rules! stored {
    ($ty:ty,$file:literal) => {
        impl $ty {
            pub fn save(&self) -> io::Result<()> {
                places::write_private(&places::data().join($file), &serde_json::to_value(self)?)
            }
            pub fn load() -> io::Result<Self> {
                let path = places::data().join($file);
                if !path.exists() {
                    return Ok(Self::default());
                }
                Ok(serde_json::from_value(places::read_private(&path)?)?)
            }
        }
    };
}
stored!(UserPreferences, "preferences.json");
stored!(AppRecipes, "recipes.json");

pub mod personal;
