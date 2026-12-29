use std::collections::HashMap;

use bytifex_utils::{
    containers::{
        dense_slot_map::DenseSlotMap,
        slot_map::{SlotMap, SlotMapIndex},
        sparse_slot_map::SparseSlotMap,
    },
    infallible::UnwrapInfallible,
};

/// The tag of the indices, which needs no trait for them to be compared, hashed or printed.
struct TestTag;

const STEPS: u32 = 10_000;

/// Checks that the map iterates over exactly the objects of `model`, in the same order with
/// each of its iterators.
fn check_iteration<M>(map: &mut M, model: &HashMap<SlotMapIndex<M::Tag>, u32>)
where
    M: SlotMap<Value = u32>,
{
    let pairs: Vec<(SlotMapIndex<M::Tag>, u32)> = map
        .iter_with_index()
        .map(|(index, value)| (index, *value))
        .collect();
    // every live object, and each of them once
    assert_eq!(pairs.len(), model.len());
    assert_eq!(pairs.iter().copied().collect::<HashMap<_, _>>(), *model);

    assert!(map.iter().eq(pairs.iter().map(|(_, value)| value)));

    // every iterator knows how many objects it has left
    let left = (pairs.len(), Some(pairs.len()));
    assert_eq!(map.iter().size_hint(), left);
    assert_eq!(map.iter_with_index().size_hint(), left);
    assert_eq!(map.iter_mut().size_hint(), left);
    {
        let mut iter = map.iter();
        if iter.next().is_some() {
            assert_eq!(iter.size_hint(), (pairs.len() - 1, Some(pairs.len() - 1)));
        }
    }
    assert!(
        map.iter_mut()
            .map(|value| *value)
            .eq(pairs.iter().map(|(_, value)| *value))
    );
}

/// Applies the random operations chosen by `seed` to a new map and to a model of it, and checks
/// the map against the model. Returns every index the map handed out, in order.
fn run_random_operations<M>(seed: u64, capacity: Option<usize>) -> Vec<SlotMapIndex<M::Tag>>
where
    M: SlotMap<Value = u32>,
{
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut map = capacity.map_or_else(M::default, M::with_capacity);
    // the live objects
    let mut model = HashMap::<SlotMapIndex<M::Tag>, u32>::new();
    let mut issued = Vec::new();

    for step in 0..STEPS {
        match rng.u16(0..1000) {
            0..350 => {
                let index = map.insert(step);
                assert_eq!(model.insert(index, step), None);
                issued.push(index);
            }
            350..450 => {
                let mut seen = None;
                let (index, value) = map
                    .insert_with_index(|index| {
                        seen = Some(*index);
                        Ok(step)
                    })
                    .infallible();
                assert_eq!(*value, step);
                assert_eq!(seen, Some(index));
                assert_eq!(model.insert(index, step), None);
                issued.push(index);
            }
            450..500 => {
                let mut leaked = None;
                let result = map.insert_with_index(|index| {
                    leaked = Some(*index);
                    Err::<u32, ()>(())
                });
                assert!(result.is_err());
                // an index that never refers to an object
                issued.extend(leaked);
            }
            500..850 if !issued.is_empty() => {
                // may be live, stale or never have referred to an object
                let index = issued[rng.usize(..issued.len())];
                let expected = model.remove(&index);
                assert_eq!(map.get(index).copied(), expected);
                assert_eq!(map.remove(index), expected);
                assert_eq!(map.get(index), None);
            }
            850..950 if !issued.is_empty() => {
                let index = issued[rng.usize(..issued.len())];
                let value = map.get_mut(index);
                assert_eq!(value.as_deref(), model.get(&index));
                if let Some(value) = value {
                    *value += 1;
                    model.entry(index).and_modify(|value| *value += 1);
                }
            }
            950..955 => {
                // decided by the object, as the maps visit their objects in different orders
                let divisor = rng.u32(2..5);
                let mut calls = 0;
                map.retain(|value| {
                    calls += 1;
                    !value.is_multiple_of(divisor)
                });
                assert_eq!(calls, model.len());
                model.retain(|_, value| !value.is_multiple_of(divisor));
            }
            955..956 => {
                let drain = map.drain();
                assert_eq!(drain.size_hint(), (model.len(), Some(model.len())));
                let mut drained: Vec<u32> = drain.collect();
                let mut expected: Vec<u32> = model.drain().map(|(_, value)| value).collect();
                drained.sort_unstable();
                expected.sort_unstable();
                assert_eq!(drained, expected);
            }
            _ => {}
        }

        assert_eq!(map.len(), model.len());
        assert_eq!(map.is_empty(), model.is_empty());
        if step % 16 == 0 {
            check_iteration(&mut map, &model);
        }
    }
    check_iteration(&mut map, &model);

    issued
}

#[test]
fn dense_and_sparse_maps_behave_alike_and_return_the_same_indices() {
    type Dense = DenseSlotMap<u32, TestTag>;
    type Sparse = SparseSlotMap<u32, TestTag>;

    for seed in 0..4 {
        let dense = run_random_operations::<Dense>(seed, None);
        let sparse = run_random_operations::<Sparse>(seed, None);
        assert!(dense.len() > STEPS as usize / 4);
        assert_eq!(dense, sparse);

        // the initial capacity changes nothing
        assert_eq!(run_random_operations::<Dense>(seed, Some(1000)), dense);
        assert_eq!(run_random_operations::<Sparse>(seed, Some(1000)), sparse);

        // nor does the size of the free slot cache
        assert_eq!(
            run_random_operations::<DenseSlotMap<u32, TestTag, 0>>(seed, None),
            dense
        );
        assert_eq!(
            run_random_operations::<DenseSlotMap<u32, TestTag, 3>>(seed, None),
            dense
        );
        assert_eq!(
            run_random_operations::<SparseSlotMap<u32, TestTag, 0>>(seed, None),
            dense
        );
        assert_eq!(
            run_random_operations::<SparseSlotMap<u32, TestTag, 3>>(seed, None),
            dense
        );
    }
}

/// Returns a map with free slots in several 64-bit words of the bitmap, and every index it
/// handed out.
#[cfg(feature = "serde")]
fn map_with_free_slots<M>() -> (M, Vec<SlotMapIndex<M::Tag>>)
where
    M: SlotMap<Value = u32>,
{
    let mut map = M::default();
    let mut issued: Vec<_> = (0..300).map(|value| map.insert(value)).collect();
    for &index in issued.iter().rev().step_by(3) {
        map.remove(index);
    }
    issued.extend((300..320).map(|value| map.insert(value)));

    (map, issued)
}

#[cfg(feature = "serde")]
#[test]
fn dense_and_sparse_maps_load_what_the_other_saved() {
    type Dense = DenseSlotMap<u32, TestTag>;
    type Sparse = SparseSlotMap<u32, TestTag>;

    let (mut dense, issued) = map_with_free_slots::<Dense>();
    let (sparse, issued_by_sparse) = map_with_free_slots::<Sparse>();
    assert_eq!(issued, issued_by_sparse);
    // the removals changed the order of the dense map
    assert!(!dense.iter_with_index().eq(sparse.iter_with_index()));

    let saved_dense = serde_json::to_string(&dense).unwrap();
    let saved_sparse = serde_json::to_string(&sparse).unwrap();
    let mut sparse_from_dense: Sparse = serde_json::from_str(&saved_dense).unwrap();
    let mut dense_from_sparse: Dense = serde_json::from_str(&saved_sparse).unwrap();

    // every index refers to the same object or to nothing, whichever map it is used with
    for &index in &issued {
        assert_eq!(sparse_from_dense.get(index), dense.get(index));
        assert_eq!(dense_from_sparse.get(index), dense.get(index));
    }
    // a sparse map iterates in slot order, and a dense map in the order of the saved objects
    assert!(
        sparse_from_dense
            .iter_with_index()
            .eq(sparse.iter_with_index())
    );
    assert!(
        dense_from_sparse
            .iter_with_index()
            .eq(sparse.iter_with_index())
    );
    assert_eq!(
        serde_json::to_string(&sparse_from_dense).unwrap(),
        saved_sparse
    );
    assert_eq!(
        serde_json::to_string(&dense_from_sparse).unwrap(),
        saved_sparse
    );

    // the free slots are reused in the same order, with the same versions
    for value in 0..100 {
        let index = dense.insert(value);
        assert_eq!(sparse_from_dense.insert(value), index);
        assert_eq!(dense_from_sparse.insert(value), index);
    }
}
