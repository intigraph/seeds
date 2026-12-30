use super::*;
use crate::vocab::term;

struct Window<'a> {
    board: &'a QuipuBackend,
    original: bool,
}

impl Backend for Window<'_> {
    fn snapshot_where_brief(&self, q: &SeedQuery) -> Result<Snapshot> {
        self.board.snapshot_where(q)
    }

    fn snapshot_closed_since_capped(
        &self,
        since: Option<&str>,
        cap: usize,
    ) -> Result<Option<Snapshot>> {
        let graph = self.board.graph_iri();
        let limit = cap + 1;
        let query = if self.original {
            format!(
                "SELECT DISTINCT ?id WHERE {{ GRAPH <{graph}> {{ ?s <{}> \"closed\" ; <{}> ?closed ; <{}> ?id ; a <{}> . FILTER(STR(?closed) >= \"{}\") }} }} LIMIT {limit}",
                term::status(), term::closed_at(), term::identifier(), term::work_item(), since.unwrap()
            )
        } else {
            crate::native::remote::closed_window_query(graph, since.unwrap(), limit)
        };
        let answer = quipu::sparql::query(self.board.store(), &query).unwrap();
        if answer.rows().len() > cap {
            return Ok(None);
        }
        let ids = answer
            .rows()
            .iter()
            .map(|row| match &row["id"] {
                quipu::types::Value::Str(id) => id.clone(),
                other => panic!("unexpected identifier {other:?}"),
            })
            .collect::<Vec<_>>();
        self.board.snapshot_items(&ids).map(Some)
    }

    fn snapshot(&self, _: Option<u64>) -> Result<Snapshot> {
        unreachable!()
    }
    fn ready_ids(&self, _: Option<u64>) -> Result<Vec<String>> {
        unreachable!()
    }
    fn claims_of(&self, _: &str) -> Result<Vec<(u64, crate::backend::Claims)>> {
        unreachable!()
    }
    fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> Result<u64> {
        unreachable!()
    }
}

#[test]
fn closed_window_preserves_hints_and_refusals() {
    let active = "Repair broken links in the installation guide";
    let stale = "Update the graphics driver for external monitors";
    let (mut board, ids) = board(&[OLD, active, stale]);
    let mut past = ctx();
    past.now = "2026-09-01T05:00:00Z".into();
    crate::engine::close(&mut board, &past, &ids[2..], None, false).unwrap();
    crate::engine::close(&mut board, &ctx(), &ids[..1], None, false).unwrap();
    for (title, strict, refuses, count) in [
        (OLD, false, false, 1),
        (NEW, true, true, 0),
        (active, false, true, 0),
        (stale, true, false, 0),
    ] {
        let check = |original| {
            let mut req = CreateReq {
                title: title.into(),
                ..Default::default()
            };
            let result = admit(
                &Window {
                    board: &board,
                    original,
                },
                &mut req,
                &[],
                None,
                Some(&mode(&[], strict)),
            );
            (result, req.extra)
        };
        let before = check(true);
        assert_eq!(before, check(false), "{title}");
        assert_eq!(before.0.is_err(), refuses, "{title}");
        if !refuses {
            let (hints, unknown) = before.0.unwrap().unwrap();
            assert_eq!(hints.len(), count, "{title}");
            assert_eq!(unknown, None);
        }
    }
}
