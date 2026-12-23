//! The period a question names when it is asked to read written dates.
use serde_json::{Value, json};

/// `temporal.window` with `"dates": true`: the ways to write a date the
/// default rules leave out. The default answers as it did.
#[test]
fn a_question_with_a_written_date_names_its_period_when_asked_to_read_dates() {
    use graphicle_memory::temporal;
    let asked = chrono::NaiveDate::from_ymd_opt(2023, 5, 30).unwrap(); // a Tuesday
    let period = |question: &str| {
        temporal::dated_window(question, asked).map(|(a, b, _)| format!("{a} {b}"))
    };
    for (question, expected) in [
        (
            "What did I eat the day before yesterday?",
            "2023-05-28 2023-05-28",
        ),
        ("What did I eat yesterday?", "2023-05-29 2023-05-29"),
        ("What did we decide on 12 March?", "2023-03-12 2023-03-12"),
        (
            "What did we decide on March 12th, 2022?",
            "2022-03-12 2022-03-12",
        ),
        ("What happened on 13 July 2023?", "2023-07-13 2023-07-13"),
        (
            "What happened on the 13th of July?",
            "2022-07-13 2022-07-13",
        ),
        ("Notes from Sept. 3", "2022-09-03 2022-09-03"),
        ("What broke on 2023-03-12?", "2023-03-12 2023-03-12"),
        ("What broke in 2023-03?", "2023-03-01 2023-03-31"),
        ("What did I pay on 25/12/2022?", "2022-12-25 2022-12-25"),
        ("What did I pay on 03/04/2022?", ""),
        ("Where was I on 29 February?", "2020-02-29 2020-02-29"),
        ("What have I read since March?", "2023-03-01 2023-05-30"),
        (
            "What have I read since last Tuesday?",
            "2023-05-23 2023-05-30",
        ),
        ("What have I read since 2021?", "2021-01-01 2023-05-30"),
        ("What changed after March 12?", "2023-03-13 2023-05-30"),
        ("What did I plan before 12 March?", "0001-01-01 2023-03-11"),
        ("What did I plan until last month?", "0001-01-01 2023-04-30"),
        (
            "What did I do between March 3 and March 9?",
            "2023-03-03 2023-03-09",
        ),
        ("Trips from 2019 to 2021", "2019-01-01 2021-12-31"),
        ("What did I do March 3-9?", "2023-03-03 2023-03-09"),
        ("Where was I from March 3 onwards?", "2023-03-03 2023-05-30"),
        ("Who called on Friday?", "2023-05-26 2023-05-26"),
        ("Who called on Tuesday?", "2023-05-23 2023-05-23"),
        ("Who called this Tuesday?", "2023-05-30 2023-05-30"),
        ("Who called on Friday last week?", "2023-05-26 2023-05-26"),
        ("Who called on Monday last week?", "2023-05-22 2023-05-22"),
        ("What did I do over the weekend?", "2023-05-27 2023-05-28"),
        ("How much did we sell in Q1?", "2023-01-01 2023-03-31"),
        ("How much did we sell in Q3?", "2022-07-01 2022-09-30"),
        ("How much did we sell in Q4 2021?", "2021-10-01 2021-12-31"),
        (
            "How much did we sell last quarter?",
            "2023-01-01 2023-03-31",
        ),
        (
            "How much did we sell in the second quarter of last year?",
            "2022-04-01 2022-06-30",
        ),
        (
            "Where did I go in March last year?",
            "2022-03-01 2022-03-31",
        ),
        (
            "What did I do between February and November?",
            "2022-02-01 2022-11-30",
        ),
        ("What is due in this June?", "2023-06-01 2023-06-30"),
        ("What is due on 28 August 2025?", "2025-08-28 2025-08-28"),
        ("Busy on May 4th am", "2023-05-04 2023-05-04"),
        (
            "What did I do the week before last?",
            "2023-05-15 2023-05-21",
        ),
        (
            "What did I do the weekend before last?",
            "2023-05-20 2023-05-21",
        ),
        ("Did I send the card to April?", ""),
        (
            "Were there any rainy days after March 5?",
            "2023-03-06 2023-05-30",
        ),
        (
            "What happened after March 5 and before March 20?",
            "2023-03-06 2023-03-19",
        ),
        (
            "What happened after January and before May?",
            "2023-02-01 2023-04-30",
        ),
        (
            "What have I done since Friday until yesterday?",
            "2023-05-26 2023-05-29",
        ),
        (
            "What happened between February and November 2021?",
            "2021-02-01 2021-11-30",
        ),
        (
            "Trips from March 3, 2019 to April 5, 2021",
            "2019-03-03 2021-04-05",
        ),
        (
            "Who called between Friday and Monday?",
            "2023-05-26 2023-05-29",
        ),
        (
            "What did we do on April 4th last year?",
            "2022-04-04 2022-04-04",
        ),
        (
            "What did we do on 4 April of last year?",
            "2022-04-04 2022-04-04",
        ),
        ("Did he confirm for this Friday?", "2023-06-02 2023-06-02"),
        ("What was our revenue in 2021 Q4?", "2021-10-01 2021-12-31"),
        (
            "What were sales in the last quarter of 2021?",
            "2021-10-01 2021-12-31",
        ),
        // No period: a habit, a distance, a verb, a count, a future day.
        ("What do I do every Friday?", ""),
        ("How many weeks before March 5 did I start?", ""),
        ("What should I pack, and may I bring the dog?", ""),
        ("What broke after 2000 users signed up?", ""),
        ("What is planned for next Friday?", ""),
        ("Which books had I read as of today?", ""),
        ("Which did I start first, the fence or the barn?", ""),
        // The first of several counts; what the default reads stays.
        (
            "What did I say last week about the March 3 meeting?",
            "2023-05-22 2023-05-28",
        ),
        (
            "How many times did I bake in the past two weeks?",
            "2023-05-16 2023-05-30",
        ),
    ] {
        assert_eq!(period(question).unwrap_or_default(), expected, "{question}");
    }
    let ask = |more: Value| {
        let mut request = json!({"operation":"temporal.window","question":"What did I plan before 12 March?",
            "asked":"2023/05/30 (Tue) 23:40"});
        for (key, value) in more.as_object().unwrap() {
            request[key] = value.clone();
        }
        graphicle_memory::dispatch(request)
    };
    assert_eq!(ask(json!({})).unwrap()["rule"], Value::Null);
    assert_eq!(
        ask(json!({"dates":true})).unwrap(),
        json!({"start":"0001-01-01","end":"2023-03-11","rule":"before"})
    );
    assert!(ask(json!({"dates":"all"})).is_err());
}
