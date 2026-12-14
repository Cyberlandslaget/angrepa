use crate::models::{
    ExecutionInserter, ExecutionModel, ExploitInserter, ExploitModel, FlagInserter, FlagModel,
    TargetInserter, TargetModel,
};
use diesel::prelude::*;
use diesel::{ExpressionMethods, PgConnection, QueryDsl, RunQueryDsl};
use lexical_sort::natural_lexical_cmp;

mod data;

pub struct Db<'a> {
    conn: &'a mut PgConnection,
}

#[derive(thiserror::Error, Debug)]
pub enum DbError {
    #[error("diesel error")]
    Diesel(#[from] diesel::result::Error),
}

/// Turns an UPDATE that matched nothing into a `NotFound` error, so callers
/// don't report success for e.g. a nonexistent exploit id
pub(crate) fn expect_one_row(updated: usize) -> Result<(), DbError> {
    match updated {
        0 => Err(DbError::Diesel(diesel::result::Error::NotFound)),
        _ => Ok(()),
    }
}

impl<'a> Db<'a> {
    pub fn new(conn: &'a mut PgConnection) -> Self {
        Self { conn }
    }

    pub fn conn(&self) -> &PgConnection {
        self.conn
    }

    // exploits

    pub fn get_exploits(&mut self) -> Result<Vec<ExploitModel>, DbError> {
        use crate::schema::exploit::dsl::*;

        let exploits = exploit.load::<ExploitModel>(self.conn)?;

        Ok(exploits)
    }

    pub fn add_exploit(&mut self, exp: &ExploitInserter) -> Result<ExploitModel, DbError> {
        use crate::schema::exploit::dsl::*;

        Ok(diesel::insert_into(exploit)
            .values(exp)
            .get_result(self.conn)?)
    }

    pub fn start_exploit(&mut self, target_id: i32) -> Result<(), DbError> {
        use crate::schema::exploit::dsl::*;

        let updated = diesel::update(exploit.filter(id.eq(target_id)))
            .set(enabled.eq(true))
            .execute(self.conn)?;

        expect_one_row(updated)
    }

    pub fn stop_exploit(&mut self, target_id: i32) -> Result<(), DbError> {
        use crate::schema::exploit::dsl::*;

        let updated = diesel::update(exploit.filter(id.eq(target_id)))
            .set(enabled.eq(false))
            .execute(self.conn)?;

        expect_one_row(updated)
    }

    /// Replaces the container pool of a single exploit
    pub fn set_docker_containers(
        &mut self,
        exploit_id: i32,
        ids: Vec<String>,
    ) -> Result<(), DbError> {
        use crate::schema::exploit::dsl::*;

        diesel::update(exploit.filter(id.eq(exploit_id)))
            .set(docker_containers.eq(ids))
            .execute(self.conn)?;

        Ok(())
    }

    // execution

    pub fn add_execution(&mut self, exec: &ExecutionInserter) -> Result<ExecutionModel, DbError> {
        use crate::schema::execution::dsl::*;

        Ok(diesel::insert_into(execution)
            .values(exec)
            .get_result(self.conn)?)
    }

    // flag

    pub fn add_flag(&mut self, fl: &FlagInserter) -> Result<(), DbError> {
        use crate::schema::flag::dsl::*;

        diesel::insert_into(flag).values(fl).execute(self.conn)?;

        Ok(())
    }

    pub fn update_flag_status(
        &mut self,
        search_text: &str,
        new_status: &str,
    ) -> Result<(), DbError> {
        use crate::schema::flag::dsl::*;

        diesel::update(flag.filter(text.eq(search_text)))
            .set(status.eq(new_status))
            .execute(self.conn)?;

        Ok(())
    }

    pub fn get_unsubmitted_flags(&mut self) -> Result<Vec<FlagModel>, DbError> {
        use crate::schema::flag::dsl::*;

        let flags = flag
            .filter(submitted.eq(false))
            .load::<FlagModel>(self.conn)?;

        Ok(flags)
    }

    pub fn set_flag_submitted(&mut self, target_id: i32) -> Result<(), DbError> {
        use crate::schema::flag::dsl::*;

        diesel::update(flag.filter(id.eq(target_id)))
            .set(submitted.eq(true))
            .execute(self.conn)?;

        Ok(())
    }

    // service

    /// Ignores conflicts
    pub fn add_service_checked(&mut self, name_str: &str) -> Result<(), DbError> {
        use crate::schema::service::dsl::*;

        diesel::insert_into(service)
            .values(name.eq(name_str))
            .on_conflict(name)
            .do_nothing()
            .execute(self.conn)?;

        Ok(())
    }

    /// since service only has a name, only return a bool
    pub fn service_exists(&mut self, name_str: &str) -> Result<bool, DbError> {
        use crate::schema::service::dsl::*;

        // is there an entry with name = name_str?
        let exists = diesel::select(diesel::dsl::exists(service.filter(name.eq(name_str))))
            .get_result(self.conn)?;

        Ok(exists)
    }

    pub fn add_target(&mut self, trg: &TargetInserter) -> Result<(), DbError> {
        use crate::schema::target::dsl::*;

        diesel::insert_into(target).values(trg).execute(self.conn)?;

        Ok(())
    }

    pub fn get_latest_nop_target(
        &mut self,
        nop_ip: &str,
        service: &str,
    ) -> Result<Option<TargetModel>, DbError> {
        use crate::schema::target;

        let out: Vec<_> = target::table
            .filter(target::team.eq(nop_ip))
            .filter(target::service.eq(service))
            .order(target::created_at.desc())
            .limit(1)
            .load::<TargetModel>(self.conn)?;

        let out = out.get(0).cloned();

        Ok(out)
    }

    pub fn get_exploitable_targets_updating(
        &mut self,
        oldest: chrono::NaiveDateTime,
    ) -> Result<Vec<(Vec<TargetModel>, ExploitModel)>, DbError> {
        use crate::schema::{execution, exploit, target};

        // to be exploitable a target must
        // 1. not already be exploited by the specific exploit
        //       (but can be exploited by another exploit)
        // 2. have an active exploit pointing to it
        // 3. not be older than the N ticks/seconds where N is the max age of a flag
        //
        // targets will also be sorted by oldest first to prioritize flags that are about to expire

        let active_exploits = exploit::table
            .filter(exploit::enabled.eq(true))
            .load::<ExploitModel>(self.conn)?;

        // targets each exploit has already run against (per exploit, see 1.)
        let mut already_exploited: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for (exploit_id, target_id) in ExecutionModel::belonging_to(&active_exploits)
            .filter(execution::finished_at.gt(oldest))
            .select((execution::exploit_id, execution::target_id))
            .load::<(i32, i32)>(self.conn)?
        {
            already_exploited
                .entry(exploit_id)
                .or_default()
                .push(target_id);
        }

        let mut target_exploits = Vec::new();

        for exploit in active_exploits {
            let done = already_exploited.remove(&exploit.id).unwrap_or_default();
            let mut targets: Vec<TargetModel> = target::table
                .filter(target::id.ne_all(&done)) // 1.
                .filter(target::service.eq(&exploit.service)) // 2.
                .filter(target::created_at.gt(oldest)) // 3.
                .order(target::created_at.asc())
                .load::<TargetModel>(self.conn)?;

            // sort by ip to make viewing an adminer easier
            targets.sort_by(|a, b| natural_lexical_cmp(&a.team, &b.team));

            target_exploits.push((targets, exploit));
        }

        Ok(target_exploits)
    }

    /// Ignores conflicts
    pub fn add_team_checked(
        &mut self,
        ip_str: &str,
        name_str: Option<&str>,
    ) -> Result<(), DbError> {
        use crate::schema::team::dsl::*;

        diesel::insert_into(team)
            .values((ip.eq(ip_str), name.eq(name_str)))
            .on_conflict(ip)
            .do_nothing()
            .execute(self.conn)?;

        Ok(())
    }
}

/// These need a migrated Postgres, e.g.
/// `ANGREPA_TEST_DATABASE_URL=postgres://angrepa:a@localhost/angrepa_test cargo test -- --ignored`.
/// Each test runs in a transaction that is rolled back.
#[cfg(test)]
mod tests {
    use super::*;

    fn test_conn() -> PgConnection {
        let url = std::env::var("ANGREPA_TEST_DATABASE_URL")
            .expect("set ANGREPA_TEST_DATABASE_URL to a migrated test database");
        let mut conn = PgConnection::establish(&url).expect("connect to test database");
        conn.begin_test_transaction().unwrap();
        conn
    }

    fn add_exploit(db: &mut Db, name: &str, containers: &[&str]) -> ExploitModel {
        db.add_service_checked("db_test_service").unwrap();
        db.add_exploit(&ExploitInserter {
            name: name.to_string(),
            service: "db_test_service".to_string(),
            blacklist: vec![],
            enabled: false,
            docker_image: "img".to_string(),
            docker_containers: containers.iter().map(|c| c.to_string()).collect(),
            pool_size: containers.len() as i32,
        })
        .unwrap()
    }

    fn containers(db: &mut Db, exploit_id: i32) -> Vec<String> {
        db.exploit(exploit_id)
            .unwrap()
            .docker_containers
            .into_iter()
            .flatten()
            .collect()
    }

    #[test]
    #[ignore = "needs ANGREPA_TEST_DATABASE_URL"]
    fn targets_exploited_by_one_exploit_stay_open_for_others() {
        let mut conn = test_conn();
        let mut db = Db::new(&mut conn);

        let a = add_exploit(&mut db, "a", &["a1"]);
        let b = add_exploit(&mut db, "b", &["b1"]);
        db.start_exploit(a.id).unwrap();
        db.start_exploit(b.id).unwrap();

        let now = chrono::Utc::now().naive_utc();
        let oldest = now - chrono::Duration::minutes(10);

        db.add_team_checked("203.0.113.1", None).unwrap();
        db.add_target(&TargetInserter {
            flag_id: "fid".into(),
            service: "db_test_service".into(),
            team: "203.0.113.1".into(),
            created_at: now,
            target_tick: 1,
        })
        .unwrap();

        let targets_for = |db: &mut Db, exploit_id: i32| -> usize {
            db.get_exploitable_targets_updating(oldest)
                .unwrap()
                .into_iter()
                .find(|(_, exploit)| exploit.id == exploit_id)
                .map(|(targets, _)| targets.iter().filter(|t| t.team == "203.0.113.1").count())
                .unwrap()
        };
        assert_eq!(targets_for(&mut db, a.id), 1);
        assert_eq!(targets_for(&mut db, b.id), 1);

        // exploit a runs against the target
        let target_id = db
            .get_exploitable_targets_updating(oldest)
            .unwrap()
            .into_iter()
            .flat_map(|(targets, _)| targets)
            .find(|t| t.team == "203.0.113.1")
            .unwrap()
            .id;
        db.add_execution(&ExecutionInserter {
            exploit_id: a.id,
            output: String::new(),
            exit_code: 0,
            started_at: now,
            finished_at: now,
            target_id,
        })
        .unwrap();

        // a is done with it, but b still has to run against it
        assert_eq!(targets_for(&mut db, a.id), 0);
        assert_eq!(targets_for(&mut db, b.id), 1);
    }

    #[test]
    #[ignore = "needs ANGREPA_TEST_DATABASE_URL"]
    fn updating_missing_rows_is_an_error() {
        let mut conn = test_conn();
        let mut db = Db::new(&mut conn);

        let missing = i32::MAX;
        assert!(db.start_exploit(missing).is_err());
        assert!(db.stop_exploit(missing).is_err());
        assert!(db
            .exploit_edit_config(missing, "x".into(), vec![], 1)
            .is_err());
        assert!(db
            .team_set_name("203.0.113.254".into(), "x".into())
            .is_err());

        let a = add_exploit(&mut db, "a", &["a1"]);
        db.start_exploit(a.id).unwrap();
        assert!(db.exploit(a.id).unwrap().enabled);
        db.stop_exploit(a.id).unwrap();
        assert!(!db.exploit(a.id).unwrap().enabled);
    }

    #[test]
    #[ignore = "needs ANGREPA_TEST_DATABASE_URL"]
    fn set_docker_containers_only_touches_one_exploit() {
        let mut conn = test_conn();
        let mut db = Db::new(&mut conn);

        let a = add_exploit(&mut db, "a", &["a1"]);
        let b = add_exploit(&mut db, "b", &["b1"]);

        db.set_docker_containers(a.id, vec!["a2".into(), "a3".into()])
            .unwrap();

        assert_eq!(containers(&mut db, a.id), vec!["a2", "a3"]);
        assert_eq!(
            containers(&mut db, b.id),
            vec!["b1"],
            "other exploit changed"
        );
    }
}
