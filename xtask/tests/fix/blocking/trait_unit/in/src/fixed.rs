// the fixture's `saman` is a module of the crate (in the workspace it is the saman crate)
use crate::saman;

pub struct Fixed;

impl crate::Source for Fixed {
    fn text(&self, _path: &str) -> String {
        String::new()
    }
}
