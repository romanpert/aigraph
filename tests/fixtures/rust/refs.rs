use crate::store::{open, Store};

const MAX: usize = 3;

struct Runner {
    store: Store,
    boxed: Box<Store>,
    maybe: Option<Store>,
    count: usize,
}

fn helper(n: usize) -> usize {
    n
}

impl Runner {
    fn go(&self, other: &Store, n: usize) -> Result<Kind, Fail> {
        self.step();
        Self::make();
        self.store.save();
        self.boxed.save();
        self.maybe.unwrap();
        self.maybe.odd();
        other.save();
        helper(n);
        let helper = 1;
        n.min(helper);
        open(MAX);
        crate::a::run();
        Store::new();
        let made = Store::open()?;
        made.save();
        let written: Store = unknown();
        written.save();
        made.rows.iter().map(helper_two).collect::<Vec<Row>>();
        nobody.save();
        thing().save();
        Ok(Kind::Plain)
    }

    fn step(&self) {}
    fn make() {}
}

fn kinds(k: Kind) -> bool {
    match k {
        Kind::Boxed(inner) => kinds(*inner),
        Kind::Plain if MAX > 2 => true,
        Fields { a, .. } => a,
        MAX => false,
        other => check(other),
    }
}

fn shadows() {
    {
        let open = 1;
        open;
    }
    open(2);
    let f = |open: usize| open + 1;
    f(1);
}

fn generic<T: Loader, U>(t: &T, u: U, d: &dyn Loader, i: impl Loader) -> Vec<T>
where
    U: Bound,
{
    t.load();
    d.load();
    i.load();
    u.other();
    T::build();
    <Store as Loader>::load(d);
    Wrapper(t);
    paths::Wrapper::<Row>(u);
    let r = &Row { id: MAX, ..Default::default() };
    r.touch();
    let w = paths::Row { id };
    for x in walk() {
        x.visit();
    }
    if let Some(s) = find() {
        s.visit();
    }
    CALLBACK.with(|c| c.visit());
}

static TABLE: &[fn()] = &[first, paths::second];

fn macros(store: &Store) {
    println!("{}", helper(1));
    assert_eq!(store.save(), Store::new(), "text helper(2)");
    vec![helper(3), crate::a::run(), thing().save()];
    shout!(open(4); fn skipped() {} if x (y) { made(5) });
    crate::shout!(a);
    matches!(k, Kind::Plain | Kind::Boxed(_));
    let helper = 2;
    format!("{}", helper(6));
}
