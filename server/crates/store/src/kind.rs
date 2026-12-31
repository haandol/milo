use schemaset::Document;

schemaset::text_enum! {
    /// A collection of entity documents: one for each record kind of the contract.
    pub enum Kind {
        AuthFlows = "authFlows",
        Baselines = "baselines",
        Benchmarks = "benchmarks",
        ControlJobs = "controlJobs",
        Decisions = "decisions",
        EvaluationCases = "evaluationCases",
        EventConnections = "eventConnections",
        EventReceipts = "eventReceipts",
        Evolutions = "evolutions",
        Examples = "examples",
        FactoryDefinitions = "factoryDefinitions",
        FactoryDrafts = "factoryDrafts",
        FactoryLoopDefinitions = "factoryLoopDefinitions",
        Feedback = "feedback",
        Memberships = "memberships",
        Ontologies = "ontologies",
        Operations = "operations",
        PatternPeriods = "patternPeriods",
        Policies = "policies",
        Profiles = "profiles",
        Projects = "projects",
        Pulls = "pulls",
        Requests = "requests",
        Reviewers = "reviewers",
        Reviews = "reviews",
        Runs = "runs",
        RuntimeExecutions = "runtimeExecutions",
        RuntimeReadiness = "runtimeReadiness",
        Screens = "screens",
        TicketReviews = "ticketReviews",
        TicketStatuses = "ticketStatuses",
        UiTestReports = "uiTestReports",
        Users = "users",
    }
}

impl Kind {
    /// The kind whose bodies the contract's type describes: `Kind::of::<cstore::Run>()` is [`Kind::Runs`]. A type
    /// that is no record kind's does not compile.
    pub fn of<T: Document>() -> Kind {
        const { named(T::NAME) }
    }
}

const fn named(name: &str) -> Kind {
    let mut at = 0;
    while at < Kind::ALL.len() {
        if equal(Kind::ALL[at].as_str().as_bytes(), name.as_bytes()) {
            return Kind::ALL[at];
        }
        at += 1;
    }
    panic!("the type is no record kind's")
}

const fn equal(a: &[u8], b: &[u8]) -> bool {
    let mut at = 0;
    while at < a.len() && at < b.len() && a[at] == b[at] {
        at += 1;
    }
    at == a.len() && at == b.len()
}
