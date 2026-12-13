//! Strict opt-in projection format. Keep legacy arguments and bytes separate.
use super::*;
use quipu::rdf_terms_v2 as terms;
use spargebra::term::{BlankNode, Literal, NamedNode, Variable};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Args {
    Legacy(QueryArgs),
    Strict(StrictArgs),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StrictArgs {
    query: String,
    term_format: String,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Args> {
    let args: Args = decode(bytes)?;
    if matches!(&args, Args::Strict(a) if a.term_format != "rdf-terms-v2") {
        return Err(unknown("unsupported projection term format"));
    }
    Ok(args)
}

impl Args {
    pub(super) fn version(&self) -> u32 {
        match self {
            Self::Legacy(_) => 1,
            Self::Strict(_) => 2,
        }
    }

    pub(super) fn render(
        &self,
        backend: &crate::quipu_backend::QuipuBackend,
        graph: &str,
        tx: u64,
    ) -> Result<String> {
        match self {
            Self::Legacy(a) => {
                serde_json::to_string(&query_scope::evaluate(backend, graph, tx, &a.query)?)
                    .map_err(|_| unknown("query encoding failed"))
            }
            Self::Strict(a) => {
                let cut = query_scope::admitted_cut(backend, graph, tx, &a.query)?;
                let ctx = query_scope::context(cut);
                let store = backend.store();
                let result =
                    terms::evaluate(|| quipu::sparql::query_temporal(store, &a.query, &ctx))?;
                if matches!(&result, quipu::sparql::QueryResult::Select {rows,..} if rows.len() > 10_000)
                {
                    return Err(unknown("projection row budget exceeded"));
                }
                let bytes =
                    terms::serialize_bounded(store, &result, false, terms::MAX_RESPONSE_BYTES)?;
                String::from_utf8(bytes).map_err(|_| unknown("invalid projection encoding"))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Cell {
    Uri {
        value: String,
    },
    Bnode {
        value: String,
    },
    Literal {
        value: String,
        datatype: String,
        #[serde(rename = "xml:lang", default, deserialize_with = "language")]
        lang: Option<String>,
    },
}

fn language<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl Cell {
    fn valid(self) -> bool {
        const LANG: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
        match self {
            Self::Uri { value } => NamedNode::new(value).is_ok(),
            Self::Bnode { value } => BlankNode::new(value).is_ok(),
            Self::Literal {
                value,
                datatype,
                lang: Some(lang),
            } => datatype == LANG && Literal::new_language_tagged_literal(value, lang).is_ok(),
            Self::Literal {
                datatype,
                lang: None,
                ..
            } => datatype != LANG && NamedNode::new(datatype).is_ok(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "result_kind", rename_all = "lowercase", deny_unknown_fields)]
enum Response {
    Ask {
        contract: String,
        #[serde(rename = "result")]
        _result: bool,
    },
    Select {
        contract: String,
        columns: Vec<String>,
        count: usize,
        rows: Vec<BTreeMap<String, Option<Cell>>>,
        truncated: bool,
    },
}

/// Validate the entire IPC payload before exposing even the first row.
pub(super) fn validate(text: &str) -> Result<()> {
    if text.len() > terms::MAX_RESPONSE_BYTES {
        return Err(unknown("projection response exceeds budget"));
    }
    let valid = match decode::<Response>(text.as_bytes())? {
        Response::Ask { contract, .. } => contract == terms::CONTRACT,
        Response::Select {
            contract,
            columns,
            count,
            rows,
            truncated,
        } => {
            let names: BTreeSet<_> = columns.iter().collect();
            contract == terms::CONTRACT
                && !truncated
                && count == rows.len()
                && count <= 10_000
                && names.len() == columns.len()
                && columns.iter().all(|v| Variable::new(v.as_str()).is_ok())
                && rows.into_iter().all(|row| {
                    row.len() == columns.len()
                        && row.into_iter().all(|(name, cell)| {
                            names.contains(&name) && cell.is_none_or(Cell::valid)
                        })
                })
        }
    };
    if !valid {
        return Err(unknown("invalid strict projection response"));
    }
    Ok(())
}
