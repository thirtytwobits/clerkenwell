//! A keyed item's identity is data: whatever an identity holds, its item has containers of its
//! own.

mod support;

use serde_json::{json, Value};
use support::*;

/// A board holding `columns` and nothing else.
fn board_of(columns: Vec<Value>) -> Value {
    json!({ "name": "Release", "columns": columns })
}

/// The cards of each column of `board`, read through a new replica and through its history.
fn cards_read_back(board: &Value) -> (Value, Value) {
    let replica = seed(BOARD, board);
    (
        read(&replica)["columns"].clone(),
        reread(BOARD, &replica)["columns"].clone(),
    )
}

/// Two cards whose column and card identities, joined by the separator of the board's container
/// templates, spell the same name: card `review.card.notes` of column `todo`, and card `notes` of
/// column `todo.card.review`. Each card keeps its own text and its own `done`.
#[test]
fn cards_whose_identities_differ_only_by_dots_read_back_as_written() {
    let mut first = card("review.card.notes", "Review the notes");
    first["done"] = json!(true);
    let second = card("notes", "Write the notes");
    let board = board_of(vec![
        column("todo", "To do", vec![first]),
        column("todo.card.review", "In review", vec![second]),
    ]);

    let (read, reread) = cards_read_back(&board);

    assert_eq!(read, board["columns"]);
    assert_eq!(reread, board["columns"]);
}

/// Identities that hold each character a container's name gives a meaning or cannot hold, and
/// identities that spell an escape of another: every column and card reads back as written.
#[test]
fn an_identity_holds_any_character() {
    let identities = [
        "a.b",
        "a%2Eb",
        "a%b",
        "a/b",
        "a\u{0}b",
        "a{b",
        "a}b",
        "{column_id}",
        "{card_id}",
        "péché mignon",
    ];
    let cards = |column: &str| {
        identities
            .iter()
            .map(|identity| card(identity, &format!("{column} holds {identity}")))
            .collect::<Vec<_>>()
    };
    let board = board_of(
        identities
            .iter()
            .map(|identity| column(identity, &format!("Column {identity}"), cards(identity)))
            .collect(),
    );

    let (read, reread) = cards_read_back(&board);

    assert_eq!(read, board["columns"]);
    assert_eq!(reread, board["columns"]);
}
