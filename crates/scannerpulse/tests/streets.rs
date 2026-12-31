mod common;

use scannerpulse::streets::{self, Block};
use sqlx::PgPool;

fn block(direction: &str, name: &str, kind: &str, low: i32, high: i32) -> Block {
    Block {
        name: name.to_string(),
        direction: direction.to_string(),
        kind: kind.to_string(),
        low,
        high,
    }
}

async fn town(pool: &PgPool) {
    let blocks = [
        block("N", "Larkmoor", "Ave", 1200, 1298),
        block("N", "Larkmoor", "Ct", 1200, 1206),
        block("N", "Birchwynn", "St", 1200, 1298),
        block("N", "Pellworth", "Dr", 1201, 1299),
        block("N", "412th", "St", 1200, 1298),
        block("S", "Quillfeather", "Ln", 1200, 1298),
        block("", "Copperfen", "Rd", 10000, 10098),
        block("S", "Saint Fennimore", "St", 1200, 1298),
        block("S", "Mt Ellersly", "Ct", 1200, 1298),
        block("E", "Beelin", "St", 1200, 1298),
    ];
    let mut conn = pool.acquire().await.unwrap();
    streets::replace(&mut conn, &blocks).await.unwrap();
}

/// The text as it is kept when the second listen gives `second`.
async fn corrected(pool: &PgPool, text: &str, second: &str) -> String {
    let doubts = streets::doubts(pool, text).await.unwrap();
    streets::corrected(text, &doubts, second)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_new_list_replaces_the_old_one_and_an_empty_one_ends_the_corrections(
    pool: PgPool,
) -> sqlx::Result<()> {
    assert_eq!(streets::held(&pool).await?, (0, 0));
    town(&pool).await;
    assert_eq!(streets::held(&pool).await?, (9, 10));
    let mut conn = pool.acquire().await?;
    streets::replace(&mut conn, &[block("N", "Wexcombe", "St", 1, 99)]).await?;
    assert_eq!(streets::held(&pool).await?, (1, 1));
    streets::replace(&mut conn, &[]).await?;
    assert_eq!(streets::held(&pool).await?, (0, 0));
    assert_eq!(streets::doubts(&pool, "1200 North Larkmore").await?, []);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_misheard_street_is_written_as_the_list_has_it(pool: PgPool) {
    town(&pool).await;
    for (text, second, want) in [
        (
            "Engine 3, 1200 North Larkmore Avenue, cross of Fifth.",
            "1200 North Larkmoor Avenue",
            "Engine 3, 1200 North Larkmoor Avenue, cross of Fifth.",
        ),
        (
            "1250 n. larkmore for a lift",
            "1250 North Larkmoor.",
            "1250 n. Larkmoor for a lift",
        ),
        // Only the name is replaced: a type the street does not have stays.
        (
            "1200 North Larkmore Street",
            "1200 North Larkmoor Avenue",
            "1200 North Larkmoor Street",
        ),
        // A house number as it is read out, and a street without a direction.
        (
            "10,001 East Copper Fin Road",
            "10,001 East Copperfen Road",
            "10,001 East Copperfen Road",
        ),
        (
            "1-2-0-0 North, North Birch Win Street.",
            "1200 North Birchwynn Street",
            "1-2-0-0 North, North Birchwynn Street.",
        ),
        // The name begins a word later.
        (
            "1200 North of Larkmore Avenue, 1250 North East Larkmore",
            "1200 North Larkmoor, 1250 North Larkmoor",
            "1200 North of Larkmoor Avenue, 1250 North East Larkmoor",
        ),
        // Said twice: both are replaced. Characters of more than one byte before it.
        (
            "Café — 1200 South Quill Feder, 1200 South Quill Feder",
            "1200 South Quillfeather",
            "Café — 1200 South Quillfeather, 1200 South Quillfeather",
        ),
        // Said the same, spelled another way: hearing the wrong spelling again,
        // or a third one, says nothing against the street.
        (
            "1200 North Larkmore Avenue",
            "1200 North Larkmore Avenue",
            "1200 North Larkmoor Avenue",
        ),
        (
            "1200 South Quill Fether Lane",
            "1200 South, Quilfeather Lane",
            "1200 South Quillfeather Lane",
        ),
        // The second listen gives one of the two.
        (
            "1200 North Larkmore, then 1200 South Quill Feder Lane",
            "1200 South Quillfeather Lane",
            "1200 North Larkmore, then 1200 South Quillfeather Lane",
        ),
    ] {
        assert_eq!(corrected(&pool, text, second).await, want);
    }
}

/// As two streets, the spellings would stand against each other, and neither
/// be written.
#[sqlx::test(migrations = "./migrations")]
async fn a_street_the_files_spell_in_two_ways_is_one_street(pool: PgPool) -> sqlx::Result<()> {
    let blocks = [
        block("N", "Lark Moor", "Ave", 1200, 1298),
        block("N", "Larkmoor", "Ave", 1200, 1298),
        block("N", "Larkmoor", "Ave", 1201, 1299),
        block("N", "'Larkmoor", "Ave", 1200, 1298),
        // The capital is right, however often the files leave it out.
        block("E", "Maclarkin", "Rd", 1200, 1298),
        block("E", "Maclarkin", "Rd", 1201, 1299),
        block("E", "Mac Larkin", "Rd", 1200, 1298),
        block("S", "Mc Fennimore", "St", 1200, 1298),
    ];
    let mut conn = pool.acquire().await?;
    streets::replace(&mut conn, &blocks).await?;
    assert_eq!(streets::held(&pool).await?, (3, 8));
    for (text, want) in [
        ("1200 North Larkmore Avenue", "1200 North Larkmoor Avenue"),
        ("1200 East McLarkin Road", "1200 East MacLarkin Road"),
        ("1200 South McFenimore St", "1200 South McFennimore St"),
    ] {
        assert_eq!(corrected(&pool, text, text).await, want);
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn an_address_that_may_be_right_or_fits_no_street_is_left_alone(pool: PgPool) {
    town(&pool).await;
    for text in [
        "1200 North Larkmoor Avenue",
        "1200 North Larkmoor and Fifth",
        "1200 North of Larkmoor Avenue",
        "1200 North, East Larkmoor",
        // Written another way, not misheard.
        "1200 South St. Fennimore",
        "1200 South Mount Ellersly Court",
        // The far side of the block, whose own range the list does not have.
        "1299 North Larkmoor",
        // The street has no such number, or not on that side of town.
        "4400 North Larkmore Avenue",
        "1200 West Larkmore Avenue",
        // A numbered street is never matched loosely.
        "1200 North 417th Street",
        "1200 North First Street",
        "1200 North Zephyrine",
        "Engine 3 to Larkmore",
        "",
    ] {
        let doubts = streets::doubts(&pool, text).await.unwrap();
        assert_eq!(doubts, [], "{text}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_listen_that_gives_another_address_leaves_the_text_as_heard(pool: PgPool) {
    town(&pool).await;
    let text = "1200 North Larkmore Avenue";
    for second in [
        "",
        "1200 North Larkmere Avenue",
        "1200 North Birchwynn Street",
        "1220 North Larkmoor Avenue",
        "1200 South Larkmoor Avenue",
        "North Larkmoor Avenue",
    ] {
        assert_eq!(corrected(&pool, text, second).await, text, "{second}");
    }
}

/// The sound key is rough: it has one key for these two, which no one would
/// say alike. Only the second listen's own spelling tells them apart.
#[sqlx::test(migrations = "./migrations")]
async fn a_name_that_is_spelled_too_differently_must_be_heard_as_the_list_has_it(pool: PgPool) {
    town(&pool).await;
    let text = "1200 East Baylen Street";
    assert_eq!(corrected(&pool, text, text).await, text);
    assert_eq!(
        corrected(&pool, text, "1200 East Beelin Street").await,
        "1200 East Beelin Street"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_hints_are_the_likely_addresses_once_and_in_alphabetical_order(pool: PgPool) {
    town(&pool).await;
    let said_twice = "1201 North Pelworth Drive, 1201 North Pelworth Drive";
    let doubts = streets::doubts(&pool, said_twice).await.unwrap();
    assert_eq!(
        streets::hints(&doubts),
        [
            "1201 North Birchwynn",
            "1201 North Larkmoor",
            "1201 North Pellworth"
        ]
    );
}
