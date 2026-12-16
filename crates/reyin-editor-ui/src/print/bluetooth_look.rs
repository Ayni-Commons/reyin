//! Looking for Bluetooth printers, shared by the desktop app and the phone app: how long a look
//! lasts, what it says while it looks, and the rounds that list printers as they appear.
//!
//! Some printers advertise only every few seconds, so one short scan can miss them. A look is
//! [`ROUNDS`] rounds of [`ROUND`]: 12 s in all, at least three advertisements of a printer that
//! advertises every 3 s and one of a printer that advertises every 10 s. After each round the
//! caller is told everything found so far.
//!
//! State ownership: none. The caller owns the list it shows; this module only merges a round's
//! finds into the list it is given.

use std::future::Future;
use std::time::Duration;

/// How long one round listens.
pub(crate) const ROUND: Duration = Duration::from_secs(4);

/// How many rounds one look makes.
pub(crate) const ROUNDS: usize = 3;

/// What a look says while it runs.
pub(crate) const LOOKING: &str = "Looking for Bluetooth printers… this can take up to 15 seconds.";

/// What a Bluetooth printer that does not answer is told as.
pub(crate) const NO_ANSWER: &str = "The printer did not answer over Bluetooth.";

/// What the person is asked to do when a printer does not answer.
pub(crate) const NO_ANSWER_NEXT: &str = "Make sure it is on and nearby, then try again.";

/// Runs [`ROUNDS`] rounds of `round` (given [`ROUND`]). Each round's finds are added to the list
/// unless `same` matches one already there, and `on_round` gets the list after each round. The
/// first failing round ends the look with its error.
pub(crate) async fn look_in_rounds<T, E, Round, Found>(
    mut round: Round,
    same: impl Fn(&T, &T) -> bool,
    mut on_round: impl FnMut(&[T]),
) -> Result<Vec<T>, E>
where
    Round: FnMut(Duration) -> Found,
    Found: Future<Output = Result<Vec<T>, E>>,
{
    let mut found: Vec<T> = Vec::new();
    for _ in 0..ROUNDS {
        for item in round(ROUND).await? {
            if !found.iter().any(|known| same(known, &item)) {
                found.push(item);
            }
        }
        on_round(&found);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A printer heard in the second round only is listed from then on, once; the list is
    /// shown after every round; a failing round ends the look.
    #[tokio::test]
    async fn rounds_list_printers_as_they_appear_once_each() {
        let heard = [vec!["a"], vec!["a", "slow"], vec!["slow"]];
        let mut next = heard.iter();
        let mut shown = Vec::new();
        let found = look_in_rounds(
            |listen| {
                assert_eq!(listen, ROUND);
                let round = next.next().cloned().unwrap_or_default();
                async move { Ok::<_, ()>(round) }
            },
            |a, b| a == b,
            |so_far| shown.push(so_far.to_vec()),
        )
        .await
        .expect("looked");
        assert_eq!(found, ["a", "slow"]);
        assert_eq!(shown, [vec!["a"], vec!["a", "slow"], vec!["a", "slow"]]);

        let failed = look_in_rounds(
            |_| async { Err::<Vec<&str>, _>("off") },
            |a, b| a == b,
            |_| panic!("nothing to show"),
        )
        .await;
        assert_eq!(failed, Err("off"));
    }

    /// The whole look stays inside what it tells the person.
    #[test]
    fn a_look_lasts_what_it_says() {
        assert!(ROUND * ROUNDS as u32 <= Duration::from_secs(15));
        assert!(LOOKING.contains("15 seconds"));
    }
}
