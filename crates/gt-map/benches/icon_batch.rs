//! Throughput of the CPU icon-mesh backend collecting N icon instances into one mesh.

use std::hint;

use criterion::{BatchSize, Criterion, Throughput};
use egui::{Color32, Pos2, Vec2};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_map::icon_mesh::{IconId, IconInstance, IconMeshBatch, IconMeshLibrary};

#[derive(Clone, Copy)]
enum InstanceCount {
    Count1000,
    Count10000,
    Count50000,
}

impl InstanceCount {
    const fn count(self) -> usize {
        match self {
            Self::Count1000 => 1_000,
            Self::Count10000 => 10_000,
            Self::Count50000 => 50_000,
        }
    }
}

impl WorkloadAxis for InstanceCount {
    const VARIANTS: &'static [Self] = &[Self::Count1000, Self::Count10000, Self::Count50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count1000 => "1000",
            Self::Count10000 => "10000",
            Self::Count50000 => "50000",
        }
    }
}

fn instances(count: usize) -> Vec<IconInstance> {
    (0..count)
        .map(|i| {
            let angle = (i as f32) * 0.37;
            let direction = Some(Vec2::new(angle.cos(), angle.sin()));
            let center = Pos2::new((i % 1920) as f32, (((i / 1920) * 7) % 1080) as f32);
            match i % 8 {
                0 => IconInstance {
                    icon: IconId::GhostFix,
                    center,
                    half_extents: Vec2::splat(9.0),
                    direction,
                    tints: [Color32::from_rgb(219, 68, 55); 3],
                },
                1 => IconInstance {
                    icon: IconId::Warning,
                    center,
                    half_extents: Vec2::splat(12.0),
                    direction: None,
                    tints: [Color32::WHITE; 3],
                },
                _ => IconInstance {
                    icon: IconId::NavArrow,
                    center,
                    half_extents: Vec2::splat(9.0),
                    direction,
                    tints: [
                        Color32::from_rgb(66, 133, 244),
                        Color32::WHITE,
                        Color32::WHITE,
                    ],
                },
            }
        })
        .collect()
}

fn collect_batch<'a>(library: &'a IconMeshLibrary, workload: &[IconInstance]) -> IconMeshBatch<'a> {
    let mut batch = IconMeshBatch::new(Some(library), PIXELS_PER_POINT);
    for &instance in workload {
        batch.push(instance);
    }
    batch
}

fn assert_collected_mesh(case: &str, library: &IconMeshLibrary, workload: &[IconInstance]) {
    let mut expected_vertices = 0_usize;
    let mut expected_indices = 0_usize;
    for instance in workload {
        let extent_px = instance.half_extents.abs().max_elem() * 2.0 * PIXELS_PER_POINT;
        let template = library.tessellation(instance.icon).mesh_for(extent_px);
        expected_vertices += template.vertices.len();
        expected_indices += template.indices.len();
    }

    let mut batch = Some(collect_batch(library, workload));
    let output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
        if let Some(batch) = batch.take() {
            batch.paint(ui.painter());
        }
    });
    let mut actual_vertices = 0_usize;
    let mut actual_indices = 0_usize;
    for clipped in &output.shapes {
        if let egui::Shape::Mesh(mesh) = &clipped.shape {
            actual_vertices += mesh.vertices.len();
            actual_indices += mesh.indices.len();
        }
    }
    assert_eq!(actual_vertices, expected_vertices, "{case} vertex count");
    assert_eq!(actual_indices, expected_indices, "{case} index count");
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if embedded icon meshes cannot decode"
)]
fn bench_batch_collect(criterion: &mut Criterion) {
    let library =
        IconMeshLibrary::embedded().expect("embedded icon meshes must decode in benchmarks");
    let mut group = criterion.benchmark_group("icon_batch");
    for &count in InstanceCount::VARIANTS {
        let workload = instances(count.count());
        let case = benchmark_case_name!("collect", count);
        assert_collected_mesh(&case, &library, &workload);

        group.throughput(Throughput::Elements(count.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || (),
                |()| collect_batch(&library, hint::black_box(&workload)),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

const PIXELS_PER_POINT: f32 = 2.0;

benchmark_entry_point!(bench_batch_collect);
