use castordb_core::{params, routines, DatabaseDriver, DbError, QueryOptions, Row};

async fn run(driver: &dyn DatabaseDriver, sql: &str) -> Vec<Row> {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(100));
    let mut rows = Vec::new();
    while let Some(page) = cursor
        .next_page()
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"))
    {
        rows.extend(page.rows);
    }
    rows
}

/// Creates each routine, which must be listed as `kind name(arguments)`, and
/// then drops it and creates it again from the code that CastorDB shows.
pub async fn routines_are_listed_and_created_again(
    driver: &dyn DatabaseDriver,
    routines: &[(&str, &str, &str)],
) -> Result<(), DbError> {
    let find = async |shown: &str| {
        let all = routines::list(driver).await?;
        let found = all
            .into_iter()
            .find(|routine| format!("{} {}", routine.kind, routine.display_name()) == shown);
        Ok::<_, DbError>(found)
    };
    for (shown, create, drop) in routines {
        run(driver, create).await;
        let first = find(shown)
            .await?
            .unwrap_or_else(|| panic!("{shown} is not listed"));
        let code = routines::definition(driver, &first).await?;
        run(driver, drop).await;
        assert!(find(shown).await?.is_none(), "{shown}");
        assert!(routines::definition(driver, &first).await.is_err(), "{shown}");

        // The Run button takes all of it, wherever the cursor is.
        for offset in [0, code.len() / 2] {
            let range = params::statement_at(Some(driver.kind()), &code, offset).expect("a statement");
            assert!(code[range.clone()].to_uppercase().starts_with("CREATE"), "{code}");
            assert!(
                code[range.end..].trim_matches([' ', '\n', ';', '/', '$']).len() <= "DELIMITER".len(),
                "{code}"
            );
        }
        run(driver, &code).await;
        let second = find(shown)
            .await?
            .unwrap_or_else(|| panic!("{shown} is not listed\n{code}"));
        assert_eq!(routines::definition(driver, &second).await?, code);
        run(driver, drop).await;
    }
    Ok(())
}
