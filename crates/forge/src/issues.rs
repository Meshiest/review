//! What the issue backends share: the cache behind [`crate::Forge::item_kind`]
//! and the order of a link list.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use crate::error::Result;
use crate::model::{IssueLink, IssueLinkKind, ItemKind, ItemRef, RepoRef};

/// Whether a number is an issue or a pull request, per repository. A number
/// never changes kind, so answers are kept for the backend's lifetime; a
/// number that does not exist (yet) is asked again next time.
#[derive(Default)]
pub(crate) struct KindCache {
    kinds: Mutex<HashMap<(String, String, String, u64), ItemKind>>,
}

impl KindCache {
    pub(crate) async fn get<F, Fut>(&self, repo: &RepoRef, number: u64, ask: F) -> Result<ItemKind>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ItemKind>>,
    {
        // Forges answer for any casing of owner and name.
        let key = (
            repo.host.to_ascii_lowercase(),
            repo.owner.to_ascii_lowercase(),
            repo.name.to_ascii_lowercase(),
            number,
        );
        let lock = || self.kinds.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kind) = lock().get(&key) {
            return Ok(*kind);
        }
        let kind = ask().await?;
        lock().insert(key, kind);
        Ok(kind)
    }
}

/// Links in a stable order (kind, then repository and number), each (kind,
/// target) once, and a `Mentioned` dropped where a stronger link to the same
/// target exists (a closing pull request is also a cross-reference).
pub(crate) fn tidy_links(mut links: Vec<IssueLink>) -> Vec<IssueLink> {
    links.sort_by(|a, b| (a.kind, &a.target.item).cmp(&(b.kind, &b.target.item)));
    links.dedup_by(|a, b| a.kind == b.kind && a.target.item == b.target.item);
    let strong: Vec<ItemRef> = links
        .iter()
        .filter(|link| link.kind != IssueLinkKind::Mentioned)
        .map(|link| link.target.item.clone())
        .collect();
    links.retain(|link| {
        link.kind != IssueLinkKind::Mentioned || !strong.contains(&link.target.item)
    });
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::model::{ItemState, LinkedItem};

    fn link(kind: IssueLinkKind, number: u64) -> IssueLink {
        IssueLink {
            kind,
            target: LinkedItem {
                item: ItemRef {
                    repo: RepoRef::new("github.com", "o", "r"),
                    kind: ItemKind::PullRequest,
                    number,
                },
                title: format!("#{number}"),
                state: ItemState::Open,
                web_url: None,
            },
        }
    }

    #[test]
    fn links_are_sorted_and_deduplicated() {
        let links = tidy_links(vec![
            link(IssueLinkKind::Mentioned, 3),
            link(IssueLinkKind::ClosedBy, 3),
            link(IssueLinkKind::Mentioned, 2),
            link(IssueLinkKind::Mentioned, 2),
            link(IssueLinkKind::Blocks, 9),
        ]);
        let kinds: Vec<(IssueLinkKind, u64)> = links
            .iter()
            .map(|link| (link.kind, link.target.item.number))
            .collect();
        assert_eq!(
            kinds,
            [
                (IssueLinkKind::Blocks, 9),
                (IssueLinkKind::ClosedBy, 3),
                (IssueLinkKind::Mentioned, 2),
            ]
        );
    }

    #[tokio::test]
    async fn kinds_are_kept_but_misses_are_not() {
        let cache = KindCache::default();
        let repo = RepoRef::new("github.com", "Octo", "R");
        let found = cache.get(&repo, 4, || async { Ok(ItemKind::PullRequest) });
        assert_eq!(found.await.unwrap(), ItemKind::PullRequest);
        let lower = RepoRef::new("github.com", "octo", "r");
        let cached = cache.get(&lower, 4, || async { panic!("asked again") });
        assert_eq!(cached.await.unwrap(), ItemKind::PullRequest);

        let missing = cache.get(&repo, 5, || async {
            Err(Error::NotFound {
                request: "5".to_owned(),
            })
        });
        assert!(missing.await.is_err());
        let again = cache.get(&repo, 5, || async { Ok(ItemKind::Issue) });
        assert_eq!(again.await.unwrap(), ItemKind::Issue);
    }
}
