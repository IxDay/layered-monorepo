use jj_lib::store_factories::StoreFactories;

fn main() -> std::process::ExitCode {
    jj_layer::runner(StoreFactories::empty).run().into()
}
