//! Following the app's language: view models hold text, so those the UI keeps are made again
//! when it changes ([`Command::LanguageChanged`](crate::Command::LanguageChanged)).

use eyeball_im::{Vector, VectorDiff};
use futures_util::{Stream, StreamExt, stream};
use tokio::sync::watch;

/// The view models `convert` makes of `items`, and their changes from then on. `language` signals
/// that the app's language has changed: they are then all made anew and reported as one reset.
pub(crate) fn converted<T: Clone + 'static, U: Clone + 'static>(
    items: Vector<T>,
    diffs: impl Stream<Item = Vec<VectorDiff<T>>> + Send + Unpin,
    language: watch::Receiver<()>,
    convert: impl Fn(T) -> U,
) -> (Vector<U>, impl Stream<Item = Vec<VectorDiff<U>>>) {
    let values = items.iter().cloned().map(&convert).collect();
    let state = (items, diffs, language, convert);
    let changes = stream::unfold(state, async |(mut items, mut diffs, mut language, convert)| {
        let changes = tokio::select! {
            batch = diffs.next() => {
                let batch = batch?;
                // Shares its nodes with the source's own vector, so this is cheap.
                batch.iter().for_each(|diff| diff.clone().apply(&mut items));
                batch.into_iter().map(|diff| diff.map(&convert)).collect()
            }
            Ok(()) = language.changed() => vec![VectorDiff::Reset { values: items.iter().cloned().map(&convert).collect() }],
        };
        Some((changes, (items, diffs, language, convert)))
    });
    (values, changes)
}

#[cfg(test)]
mod tests {
    use ferrune_l10n::{Language, isolate, set_language, tr};
    use tokio::sync::mpsc;

    use super::*;

    #[tokio::test]
    async fn a_new_language_makes_every_item_again() {
        let _language = isolate();
        let (diffs, mut inbox) = mpsc::unbounded_channel();
        let inbox = stream::poll_fn(move |cx| inbox.poll_recv(cx));
        let (changed, language) = watch::channel(());
        let left = |who: &str| tr!("{who} left the room", who);
        let (mut values, changes) = converted(Vector::from_iter(["Ann", "Bob"]), inbox, language, left);
        let mut changes = std::pin::pin!(changes);
        assert_eq!(values, Vector::from_iter(["Ann left the room", "Bob left the room"].map(str::to_owned)));

        diffs.send(vec![VectorDiff::Remove { index: 0 }, VectorDiff::PushBack { value: "Cleo" }]).expect("open");
        changes.next().await.expect("the diffs").into_iter().for_each(|diff| diff.apply(&mut values));

        set_language(Language::German);
        changed.send_replace(());
        changes.next().await.expect("a reset").into_iter().for_each(|diff| diff.apply(&mut values));
        assert_eq!(values, Vector::from_iter(["Bob hat den Raum verlassen", "Cleo hat den Raum verlassen"].map(str::to_owned)));

        diffs.send(vec![VectorDiff::PopFront]).expect("open");
        changes.next().await.expect("the diffs").into_iter().for_each(|diff| diff.apply(&mut values));
        assert_eq!(values.len(), 1, "later diffs apply to the new rows");
    }
}
