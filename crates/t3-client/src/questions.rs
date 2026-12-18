use crate::Client;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputRequest {
    pub request_id: String,
    pub questions: Vec<Question>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multi_select: bool,
    pub min_selections: Option<usize>,
    pub allow_custom_answer: Option<bool>,
    pub required: Option<bool>,
    pub initial_answer: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
    pub value: Option<String>,
}

impl Question {
    fn offered(&self, value: &str) -> bool {
        self.options
            .iter()
            .any(|o| o.value.as_deref().unwrap_or(&o.label) == value)
    }

    fn accepts(&self, value: Option<&Value>) -> bool {
        match value {
            None => self.required == Some(false),
            Some(Value::String(s)) => {
                (!self.multi_select && self.offered(s))
                    || (self.allow_custom_answer != Some(false)
                        && !(self.multi_select
                            && self.required == Some(true)
                            && self.min_selections.is_some())
                        && (!s.trim().is_empty()
                            || self.initial_answer.is_some()
                            || self.required == Some(false)))
            }
            Some(Value::Array(items)) if self.multi_select => {
                if items.is_empty() {
                    return self.required != Some(true);
                }
                let mut seen = std::collections::HashSet::new();
                items.len() >= self.min_selections.unwrap_or(1)
                    && items.iter().all(|v| {
                        v.as_str()
                            .is_some_and(|s| self.offered(s) && seen.insert(s))
                    })
            }
            _ => false,
        }
    }
}

impl Client {
    pub async fn answer(
        &self,
        thread: &str,
        input: &InputRequest,
        answers: &Map<String, Value>,
    ) -> Result<()> {
        ensure!(
            !input.questions.is_empty()
                && answers
                    .keys()
                    .all(|id| input.questions.iter().any(|q| &q.id == id)),
            "The questions have changed"
        );
        for q in &input.questions {
            ensure!(
                q.accepts(answers.get(&q.id)),
                "Check your answer to {}",
                q.header
            );
        }
        self.dispatch(json!({"type":"runtime-request.respond","threadId":thread,
            "requestId":input.request_id,"answers":answers}))
            .await
    }
}

#[test]
fn required_multi_select_checks_exact_values_and_distinct_choices() {
    let q: Question = serde_json::from_value(json!({"id":"x","header":"Pick","question":"Which?",
    "multiSelect":true,"required":true,"minSelections":2,"options":[
        {"label":"One","description":"First","value":" 1 "},{"label":"Two","description":"Second"}
    ]}))
    .unwrap();
    assert!(!q.accepts(Some(&json!("other"))));
    assert!(!q.accepts(Some(&json!(["One", "Two"]))));
    assert!(!q.accepts(Some(&json!(["Two", "Two"]))));
    assert!(q.accepts(Some(&json!([" 1 ", "Two"]))));
}
