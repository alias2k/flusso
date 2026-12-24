#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use config::yaml::SchemaYaml;
use kernel::{GenericValue, IndexName, IndexSchema, ParseFrom};
use source::SourceSpec;

use super::*;

#[derive(Debug)]
struct Fixed(Vec<Document>);

#[async_trait]
impl DocumentBuilder for Fixed {
    async fn resolve(
        &self,
        _: &TableName,
        _: &RowKey,
        _: Option<&RowImage>,
        _: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        Ok(Vec::new())
    }

    async fn build(&self, _: &DocumentId) -> Result<Document> {
        Ok(self.0.first().unwrap().clone())
    }

    async fn build_many(&self, _: &[DocumentId]) -> Result<Vec<Document>> {
        Ok(self.0.clone())
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        vec![IndexName::try_new("products").unwrap()]
    }

    /// Keys 1 to 3, one past `after`.
    async fn last_key(&self, _: &IndexName) -> Result<Option<RowKey>> {
        Ok(Some(id(3).key))
    }

    async fn estimated_keys(&self, _: &IndexName) -> Result<Option<u64>> {
        Ok(Some(3))
    }

    async fn keys(
        &self,
        _: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> Result<source::document::KeyPage> {
        let keys: Result<Vec<RowKey>> = async {
            let number = |key: &RowKey| match key.0.first() {
                Some((_, GenericValue::BigInt(n))) => *n,
                _ => 4,
            };
            let start = after.map_or(1, |after| number(after) + 1);
            Ok((start..=number(through))
                .take(limit)
                .map(|n| id(n).key)
                .collect())
        }
        .await;
        Ok(source::document::KeyPage::of(keys?, limit))
    }
}

fn id(key: i64) -> DocumentId {
    DocumentId {
        index: IndexName::try_new("products").unwrap(),
        key: RowKey(vec![(
            kernel::ColumnName::try_new("id").unwrap(),
            GenericValue::BigInt(key),
        )]),
    }
}

fn scripts(field_script: &str) -> Scripts {
    let yaml = format!(
        "version: 1\ntable: products\nfields:\n  - long: n\n    required: true\n    script: '{field_script}'\n"
    );
    let schema = IndexSchema::try_from(SchemaYaml::try_parse(&yaml).unwrap()).unwrap();
    let index = IndexName::try_new("products").unwrap();
    Scripts::compile(&SourceSpec::new(BTreeMap::from([(index, schema)]))).unwrap()
}

fn body() -> GenericValue {
    GenericValue::Map(BTreeMap::from([("n".to_owned(), GenericValue::Null)]))
}

#[tokio::test]
async fn upserts_are_finished_and_a_failure_becomes_failed() {
    let inner: Arc<dyn DocumentBuilder> = Arc::new(Fixed(vec![
        Document::Upsert {
            id: id(1),
            body: body(),
        },
        Document::Delete { id: id(2) },
    ]));
    let ok = ScriptedBuilder::wrap(Arc::clone(&inner), scripts("41 + 1"));
    let built = ok.build_many(&[id(1), id(2)]).await.unwrap();
    assert!(matches!(
        &built[..],
        [Document::Upsert { body: GenericValue::Map(m), .. }, Document::Delete { .. }]
            if m.get("n") == Some(&GenericValue::BigInt(42))
    ));

    let failing = ScriptedBuilder::wrap(inner, scripts("\"x\""));
    let built = failing.build_many(&[id(1), id(2)]).await.unwrap();
    assert!(matches!(
        &built[..],
        [Document::Failed { failure, .. }, Document::Delete { .. }] if failure.field == "n"
    ));
}

#[tokio::test]
async fn a_backfill_walks_the_inner_builders_keys() {
    let builder = ScriptedBuilder::wrap(Arc::new(Fixed(Vec::new())), scripts("1"));
    let index = IndexName::try_new("products").unwrap();
    assert_eq!(builder.backfill_indexes(), [index.clone()]);
    let through = builder.last_key(&index).await.unwrap().unwrap();
    assert_eq!(through, id(3).key);
    assert_eq!(builder.estimated_keys(&index).await.unwrap(), Some(3));
    let scope = source::document::KeyScope::Documents;
    let first = builder
        .keys(&index, None, &through, 2, scope)
        .await
        .unwrap();
    assert_eq!(first.keys, [id(1).key, id(2).key]);
    assert!(!first.ended);
    let rest = builder
        .keys(&index, first.read_through.as_ref(), &through, 2, scope)
        .await
        .unwrap();
    assert_eq!(rest.keys, [id(3).key]);
    assert!(rest.ended);
}
