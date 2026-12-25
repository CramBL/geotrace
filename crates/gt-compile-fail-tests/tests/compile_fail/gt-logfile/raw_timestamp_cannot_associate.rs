use gt_logfile::RecordingAssociationIndex;
use gt_types::AssociationWindow;
use jiff::Timestamp;

fn associate(index: RecordingAssociationIndex<'_>, reset_time: Timestamp) {
    index.position_at(reset_time, AssociationWindow::ZERO);
}

fn main() {}
