use gt_types::AssociationWindow;
use jiff::SignedDuration;

fn main() {
    let _window = AssociationWindow(SignedDuration::from_nanos(-1));
}
