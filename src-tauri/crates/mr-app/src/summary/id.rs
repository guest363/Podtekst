pub fn new_job_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
