//! Replis du graphe : une suite de commits d'une même branche, rangée derrière
//! le premier d'entre eux.
//!
//! Un repli ne cache que ce qui peut l'être sans fausser le dessin. Un commit
//! où s'attache une autre branche — un merge, un point de départ, le parent
//! que désigne un merge — reste à l'écran, comme celui qui porte une branche
//! ou un tag : le graphe replié dit toujours vrai. Les lignes des branches
//! parallèles, mêlées à celles du repli par l'ordre des dates, ne bougent pas.
//!
//! Les lignes cachées restent dans le [`GraphStore`] : un repli n'est qu'une
//! façon de le parcourir. Le curseur et le haut de la vue sont toujours sur
//! une ligne montrée.

use std::collections::{BTreeMap, HashMap};

use crate::log::graph::{GraphStore, Next, Oid};

/// Un repli, rangé à la ligne de son premier commit, qui reste à l'écran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fold {
    /// Colonne de la branche.
    pub col: usize,
    /// Dernière ligne cachée. Tous les commits de la colonne jusqu'à elle le sont.
    pub last: usize,
    /// Nombre de commits cachés.
    pub count: usize,
    /// Repli d'une branche, qui va aussi loin qu'elle ; sinon celui d'une
    /// sélection, qui s'arrête où elle s'arrêtait.
    pub open: bool,
}

/// Repli en cours de calcul : il s'étend tant que la branche continue, et
/// reprend quand la suite de l'historique arrive.
struct Walk {
    head: usize,
    /// Dernier commit de la branche déjà examiné.
    at: usize,
    /// Commit où s'arrêter, pour un repli retrouvé après une relecture.
    until: Option<Oid>,
}

/// Ce qu'un commit doit avoir pour rester à l'écran quoi qu'il arrive : une
/// branche ou un tag à montrer.
pub type Keeps<'a> = &'a dyn Fn(usize) -> bool;

#[derive(Default)]
pub struct Folds {
    heads: BTreeMap<usize, Fold>,
    /// Lignes cachées, dans l'ordre.
    hidden: Vec<usize>,
    walks: Vec<Walk>,
    /// Replis à retrouver quand l'historique est relu : le premier commit, et
    /// le dernier caché — aucun pour le repli d'une branche entière.
    pending: HashMap<Oid, Option<Oid>>,
}

impl Folds {
    pub fn is_hidden(&self, row: usize) -> bool {
        self.hidden.binary_search(&row).is_ok()
    }

    /// Le repli dont cette ligne est le premier commit.
    pub fn at(&self, row: usize) -> Option<&Fold> {
        self.heads.get(&row)
    }

    /// Nombre de commits cachés, tous replis confondus.
    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heads.is_empty() && self.walks.is_empty() && self.pending.is_empty()
    }

    /// Lignes cachées dans `[from, to)`.
    fn hidden_in(&self, from: usize, to: usize) -> usize {
        self.hidden.partition_point(|&row| row < to) - self.hidden.partition_point(|&row| row < from)
    }

    /// Lignes montrées de `from` à `to`, la seconde exclue.
    pub fn visible_between(&self, from: usize, to: usize) -> usize {
        to.saturating_sub(from) - self.hidden_in(from, to.max(from))
    }

    /// La ligne montrée la plus proche, à `row` ou au-dessus.
    pub fn visible_at_or_above(&self, row: usize) -> usize {
        let mut row = row;
        while row > 0 && self.is_hidden(row) {
            row -= 1;
        }
        row
    }

    /// Avance de `delta` lignes montrées depuis `from`, sans sortir des `len`
    /// lignes chargées. Les lignes cachées ne comptent pas.
    pub fn step(&self, from: usize, delta: isize, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        let mut row = from.min(len - 1);
        let mut left = delta.unsigned_abs();
        if delta >= 0 {
            let mut i = self.hidden.partition_point(|&hidden| hidden <= row);
            loop {
                let wall = self.hidden.get(i).copied().unwrap_or(usize::MAX).min(len);
                // Lignes montrées d'ici à la prochaine ligne cachée.
                let run = wall - row - 1;
                if left <= run {
                    return row + left;
                }
                (row, left) = (row + run, left - run);
                // Les lignes cachées qui se suivent se franchissent d'un pas.
                let mut after = wall;
                while self.hidden.get(i) == Some(&after) {
                    (i, after) = (i + 1, after + 1);
                }
                if after >= len {
                    return row;
                }
                (row, left) = (after, left - 1);
            }
        }
        let mut i = self.hidden.partition_point(|&hidden| hidden < row);
        loop {
            let Some(wall) = i.checked_sub(1).map(|i| self.hidden[i]) else {
                return row.saturating_sub(left);
            };
            let run = row - wall - 1;
            if left <= run {
                return row - left;
            }
            (row, left) = (row - run, left - run);
            let mut before = wall;
            while i > 0 && self.hidden[i - 1] == before {
                i -= 1;
                // La première ligne n'est jamais cachée : un repli a son commit au-dessus.
                let Some(above) = before.checked_sub(1) else { return row };
                before = above;
            }
            (row, left) = (before, left - 1);
        }
    }

    /// Replis commencés au-dessus de `row` et qui se poursuivent au-delà : la
    /// dernière ligne cachée et la colonne de chacun.
    pub fn covering(&self, row: usize) -> Vec<(usize, usize)> {
        self.heads.range(..row).filter(|(_, fold)| fold.last > row).map(|(_, fold)| (fold.last, fold.col)).collect()
    }

    /// Le premier commit du repli qui cache cette ligne.
    pub fn holder(&self, store: &GraphStore, row: usize) -> Option<usize> {
        let col = store.col(row);
        let holds = |(_, fold): &(&usize, &Fold)| fold.col == col && fold.last >= row;
        self.heads.range(..row).rev().find(holds).map(|(head, _)| *head)
    }

    /// Le commit de la ligne peut-il se ranger derrière celui qui le précède
    /// sur sa branche ? Renvoie ce dernier. Il faut qu'aucune autre branche ne
    /// s'attache au commit, et qu'il ne porte rien à montrer.
    fn hides_under(store: &GraphStore, row: usize, keeps: Keeps) -> Option<usize> {
        let (prev, joined) = store.above(row)?;
        // Ce qui n'est pas commité n'est le premier commit d'aucun repli.
        let free = !joined && !store.crosses(row) && !keeps(row) && !store.oid(prev).is_worktree();
        free.then_some(prev)
    }

    /// Le commit de la ligne ouvrirait un repli : il tient sa place dans le
    /// graphe, et celui qui le suit sur sa branche peut se ranger derrière lui.
    pub fn foldable(&self, store: &GraphStore, row: usize, keeps: Keeps) -> bool {
        if self.heads.contains_key(&row) || store.oid(row).is_worktree() || Self::hides_under(store, row, keeps).is_some() {
            return false;
        }
        matches!(store.below(row), Next::Commit { row: next, joined: false } if !store.crosses(next) && !keeps(next))
    }

    /// Range `row` derrière `head`. Un repli qui commençait à `row` est repris
    /// avec lui : les replis ne s'emboîtent pas.
    fn hide(&mut self, store: &GraphStore, head: usize, row: usize, open: bool) {
        let mut fold = self.heads.remove(&head).unwrap_or(Fold { col: store.col(head), last: head, count: 0, open });
        fold.open = open;
        if let Some(inner) = self.heads.remove(&row) {
            fold.count += inner.count;
            fold.last = fold.last.max(inner.last);
            self.walks.retain(|walk| walk.head != row);
        }
        if let Err(place) = self.hidden.binary_search(&row) {
            self.hidden.insert(place, row);
            fold.count += 1;
        }
        fold.last = fold.last.max(row);
        self.heads.insert(head, fold);
    }

    /// Étend les replis en cours aussi loin que leur branche le permet. `done` :
    /// l'historique est lu en entier, il n'y a plus rien à attendre.
    fn advance(&mut self, store: &GraphStore, keeps: Keeps, done: bool) {
        for mut walk in std::mem::take(&mut self.walks) {
            let waiting = loop {
                // Un autre repli a pris ce commit : celui-ci n'a plus lieu d'être.
                if self.is_hidden(walk.head) {
                    break false;
                }
                match store.below(walk.at) {
                    Next::Commit { row, joined } => {
                        let last = walk.until == Some(store.oid(row));
                        if !self.is_hidden(row) {
                            if joined || store.crosses(row) || keeps(row) {
                                break false;
                            }
                            self.hide(store, walk.head, row, walk.until.is_none());
                        }
                        walk.at = row;
                        if last {
                            break false;
                        }
                    }
                    Next::End => break false,
                    Next::Unloaded => break !done,
                }
            };
            if waiting {
                self.walks.push(walk);
            }
        }
    }

    /// Replie la branche autour de `row` : du commit qui tient sa place dans le
    /// graphe, au-dessus, jusqu'au prochain qui tient la sienne. Renvoie le
    /// premier commit du repli et le nombre de ceux qu'il vient de cacher.
    pub fn collapse_branch(&mut self, store: &GraphStore, row: usize, keeps: Keeps, done: bool) -> (usize, usize) {
        let mut head = row;
        while let Some(prev) = Self::hides_under(store, head, keeps) {
            head = prev;
        }
        if store.oid(head).is_worktree() {
            return (head, 0);
        }
        let before = self.hidden.len();
        self.walks.retain(|walk| walk.head != head);
        self.walks.push(Walk { head, at: head, until: None });
        self.advance(store, keeps, done);
        let hidden = self.hidden.len() - before;
        // Rien à ranger pour l'instant : le repli n'attend pas la suite en silence.
        if hidden == 0 && !self.heads.contains_key(&head) {
            self.walks.retain(|walk| walk.head != head);
        }
        (head, hidden)
    }

    /// Replie les commits d'une branche de `top` à `bottom`, compris. Un commit
    /// qui doit rester à l'écran coupe le repli en deux : la suite se range
    /// derrière lui. Renvoie le nombre de commits cachés, et de ceux qui restent.
    pub fn collapse_range(&mut self, store: &GraphStore, top: usize, bottom: usize, keeps: Keeps) -> (usize, usize) {
        let (mut head, mut at) = (top, top);
        let (mut hidden, mut kept) = (0, 0);
        while at < bottom {
            let Next::Commit { row, joined } = store.below(at) else { break };
            if row > bottom {
                break;
            }
            if !self.is_hidden(row) {
                if joined || store.crosses(row) || keeps(row) {
                    head = row;
                    kept += 1;
                } else {
                    self.hide(store, head, row, false);
                    hidden += 1;
                }
            }
            at = row;
        }
        (hidden, kept)
    }

    /// Défait le repli qui commence à `head` ; renvoie le nombre de commits rendus.
    pub fn expand(&mut self, store: &GraphStore, head: usize) -> usize {
        let Some(fold) = self.heads.remove(&head) else { return 0 };
        self.walks.retain(|walk| walk.head != head);
        let before = self.hidden.len();
        // La colonne n'a qu'une branche entre ces deux lignes : tous ses commits sont du repli.
        self.hidden.retain(|&row| !(row > head && row <= fold.last && store.col(row) == fold.col));
        before - self.hidden.len()
    }

    /// Défait le repli qui cache `row`, s'il y en a un.
    pub fn reveal(&mut self, store: &GraphStore, row: usize) {
        if self.is_hidden(row)
            && let Some(head) = self.holder(store, row)
        {
            self.expand(store, head);
        }
    }

    /// Défait tous les replis ; renvoie le nombre de commits rendus.
    pub fn expand_all(&mut self) -> usize {
        let count = self.hidden.len();
        *self = Folds::default();
        count
    }

    /// Le commit suivant de la branche qu'on voit à l'écran, vers le bas ou
    /// vers le haut : ceux d'un repli se franchissent.
    pub fn along(&self, store: &GraphStore, row: usize, down: bool) -> Option<usize> {
        let mut row = row;
        loop {
            row = match down {
                true => match store.below(row) {
                    Next::Commit { row, .. } => row,
                    _ => return None,
                },
                false => store.above(row)?.0,
            };
            if !self.is_hidden(row) {
                return Some(row);
            }
        }
    }

    /// L'historique va être relu : les replis se retiennent par leurs commits,
    /// les numéros de ligne ne vaudront plus.
    pub fn suspend(&mut self, store: &GraphStore) {
        for (head, fold) in &self.heads {
            self.pending.insert(store.oid(*head), (!fold.open).then(|| store.oid(fold.last)));
        }
        for walk in &self.walks {
            self.pending.entry(store.oid(walk.head)).or_insert(walk.until);
        }
    }

    /// Oublie les lignes : celles du graphe ne sont plus les mêmes.
    pub fn clear_rows(&mut self) {
        (self.heads, self.hidden, self.walks) = Default::default();
    }

    /// Des lignes sont arrivées à partir de `from` : les replis retenus s'y
    /// retrouvent, et ceux qui attendaient la suite de leur branche s'étendent.
    pub fn resume(&mut self, store: &GraphStore, from: usize, keeps: Keeps, done: bool) {
        if !self.pending.is_empty() {
            for row in from..store.len() {
                if let Some(until) = self.pending.remove(&store.oid(row))
                    && !self.is_hidden(row)
                {
                    self.walks.push(Walk { head: row, at: row, until });
                }
            }
        }
        if !self.walks.is_empty() {
            self.advance(store, keeps, done);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::graph::{Batch, Layout};

    fn oid(n: u8) -> Oid {
        Oid::from_bytes(&[n; 20])
    }

    fn store(history: &[(u8, &[u8])]) -> GraphStore {
        let mut layout = Layout::default();
        let mut batch = Batch::default();
        for (id, parents) in history {
            let parents: Vec<Oid> = parents.iter().map(|p| oid(*p)).collect();
            let (col, cells) = layout.push(&oid(*id), &parents);
            batch.push(&oid(*id), col, cells);
        }
        let mut store = GraphStore::default();
        store.append(batch);
        store
    }

    /// Lignes montrées, par le numéro de leur commit.
    fn shown(folds: &Folds, store: &GraphStore) -> Vec<u8> {
        (0..store.len()).filter(|row| !folds.is_hidden(*row)).map(|row| store.oid(row).as_bytes()[0]).collect()
    }

    const NONE: Keeps = &|_| false;

    /// main : 9 (merge de 8) 7 5 3 2 1 ; feature : 8 6 4, partie de 3.
    ///
    /// ```text
    /// ●─╮   9
    /// │ ●   8
    /// ● │   7
    /// │ ●   6
    /// ● │   5
    /// │ ●   4
    /// ●─╯   3
    /// ●     2
    /// ●     1
    /// ```
    const HISTORY: &[(u8, &[u8])] =
        &[(9, &[7, 8]), (8, &[6]), (7, &[5]), (6, &[4]), (5, &[3]), (4, &[3]), (3, &[2]), (2, &[1]), (1, &[])];

    #[test]
    fn a_branch_is_followed_through_the_parallel_ones() {
        let store = store(HISTORY);
        assert_eq!(store.below(1), Next::Commit { row: 3, joined: false });
        assert_eq!(store.below(3), Next::Commit { row: 5, joined: false });
        // La colonne de la branche se referme sur le commit dont elle est partie.
        assert_eq!(store.below(5), Next::End);
        assert_eq!(store.above(5), Some((3, false)));
        // Le premier commit de la branche : au-dessus, sa colonne s'ouvre pour le merge.
        assert_eq!(store.above(1), None);
        assert_eq!(store.below(0), Next::Commit { row: 2, joined: false });
        assert_eq!(store.below(8), Next::End);
        assert!(store.crosses(0) && store.crosses(6) && !store.crosses(2));
    }

    #[test]
    fn a_branch_folds_behind_its_first_commit() {
        let store = store(HISTORY);
        let mut folds = Folds::default();
        // Depuis le milieu de la branche : tout le tronçon se replie, derrière 8.
        assert_eq!(folds.collapse_branch(&store, 3, NONE, true), (1, 2));
        assert_eq!(shown(&folds, &store), [9, 8, 7, 5, 3, 2, 1]);
        assert_eq!(folds.at(1), Some(&Fold { col: 1, last: 5, count: 2, open: true }));
        assert_eq!(folds.holder(&store, 5), Some(1));
        // Les lignes de main, entre deux, sont longées par le repli.
        assert_eq!(folds.covering(2), [(5, 1)]);
        assert_eq!(folds.expand(&store, 1), 2);
        assert_eq!(shown(&folds, &store).len(), 9);
        assert!(folds.is_empty());
    }

    #[test]
    fn a_commit_another_branch_hangs_on_stays() {
        let store = store(HISTORY);
        let mut folds = Folds::default();
        // main : 7 et 5 se rangent derrière le merge ; 3, d'où part la branche, reste.
        assert_eq!(folds.collapse_branch(&store, 4, NONE, true), (0, 2));
        assert_eq!(shown(&folds, &store), [9, 8, 6, 4, 3, 2, 1]);
        // Sous lui, un autre tronçon : 2 et 1.
        assert!(folds.foldable(&store, 6, NONE) && !folds.foldable(&store, 7, NONE) && !folds.foldable(&store, 0, NONE));
        assert_eq!(folds.collapse_branch(&store, 8, NONE, true), (6, 2));
        assert_eq!(shown(&folds, &store), [9, 8, 6, 4, 3]);
        assert_eq!(folds.hidden_count(), 4);
        assert_eq!(folds.expand_all(), 4);
    }

    #[test]
    fn a_label_or_a_merge_target_stays() {
        // 4 fusionne 2 dans main pendant que la branche continue avec 3.
        //
        // ●     5
        // │ ●   3
        // ●─┤   4
        // │ ●   2
        // ●─╯   1
        let store = store(&[(5, &[4]), (3, &[2]), (4, &[1, 2]), (2, &[1]), (1, &[])]);
        assert_eq!(store.below(1), Next::Commit { row: 3, joined: true });
        let mut folds = Folds::default();
        assert_eq!(folds.collapse_branch(&store, 1, NONE, true), (1, 0));
        assert!(!folds.foldable(&store, 1, NONE));

        // Un commit qui porte une branche ou un tag ne se cache pas.
        let store = store_linear();
        let tagged: Keeps = &|row| row == 2;
        assert_eq!(folds.collapse_branch(&store, 1, tagged, true), (0, 1));
        assert_eq!(shown(&folds, &store), [5, 3, 2, 1]);
        assert!(folds.foldable(&store, 2, tagged));
    }

    fn store_linear() -> GraphStore {
        store(&[(5, &[4]), (4, &[3]), (3, &[2]), (2, &[1]), (1, &[])])
    }

    #[test]
    fn a_selection_folds_and_is_cut_where_a_commit_must_stay() {
        let store = store_linear();
        let mut folds = Folds::default();
        assert_eq!(folds.collapse_range(&store, 1, 2, NONE), (1, 0));
        assert_eq!(shown(&folds, &store), [5, 4, 2, 1]);
        assert_eq!(folds.at(1), Some(&Fold { col: 0, last: 2, count: 1, open: false }));
        // Une sélection plus large reprend le repli qu'elle recouvre.
        assert_eq!(folds.collapse_range(&store, 0, 3, NONE), (2, 0));
        assert_eq!(shown(&folds, &store), [5, 1]);
        assert_eq!(folds.at(0).map(|fold| (fold.count, fold.last)), Some((3, 3)));
        assert_eq!(folds.at(1), None);
        folds.expand_all();

        // 3 doit rester : il coupe le repli, et la suite se range derrière lui.
        let kept: Keeps = &|row| row == 2;
        assert_eq!(folds.collapse_range(&store, 0, 4, kept), (3, 1));
        assert_eq!(shown(&folds, &store), [5, 3]);
        assert_eq!((folds.at(0).map(|fold| fold.count), folds.at(2).map(|fold| fold.count)), (Some(1), Some(2)));
    }

    #[test]
    fn steps_count_the_rows_on_screen() {
        let store = store(HISTORY);
        let mut folds = Folds::default();
        folds.collapse_branch(&store, 1, NONE, true);
        folds.collapse_branch(&store, 7, NONE, true);
        // Montrées : 0 1 2 4 6, cachées : 3 5 7 8.
        assert_eq!(shown(&folds, &store), [9, 8, 7, 5, 3]);
        assert_eq!(folds.step(0, 3, 9), 4);
        assert_eq!(folds.step(2, 1, 9), 4);
        assert_eq!(folds.step(4, 1, 9), 6);
        assert_eq!(folds.step(6, 1, 9), 6);
        assert_eq!(folds.step(0, isize::MAX, 9), 6);
        assert_eq!(folds.step(6, -1, 9), 4);
        assert_eq!(folds.step(6, -3, 9), 1);
        assert_eq!(folds.step(4, isize::MIN, 9), 0);
        assert_eq!(folds.visible_between(0, 6), 4);
        assert_eq!(folds.visible_at_or_above(8), 6);
        // Le long d'une branche, les commits d'un repli se franchissent.
        assert_eq!(folds.along(&store, 0, true), Some(2));
        assert_eq!(folds.along(&store, 4, true), Some(6));
        assert_eq!(folds.along(&store, 6, true), None);
        assert_eq!(folds.along(&store, 6, false), Some(4));
    }

    #[test]
    fn folds_are_found_again_when_the_history_is_read_again() {
        let whole = store(HISTORY);
        let mut folds = Folds::default();
        folds.collapse_branch(&whole, 1, NONE, true);
        folds.collapse_range(&whole, 6, 7, NONE);
        folds.suspend(&whole);
        folds.clear_rows();
        assert!(shown(&folds, &whole).len() == 9 && !folds.is_empty());

        // L'historique revient en deux lots : le repli de la branche attend sa suite.
        let (mut layout, mut again) = (Layout::default(), GraphStore::default());
        for (lot, done) in [(&HISTORY[..4], false), (&HISTORY[4..], true)] {
            let (from, mut batch) = (again.len(), Batch::default());
            for (id, parents) in lot {
                let parents: Vec<Oid> = parents.iter().map(|p| oid(*p)).collect();
                let (col, cells) = layout.push(&oid(*id), &parents);
                batch.push(&oid(*id), col, cells);
            }
            again.append(batch);
            folds.resume(&again, from, NONE, done);
        }
        assert_eq!(shown(&folds, &again), [9, 8, 7, 5, 3, 1]);
        // Celui de la sélection s'arrête où elle s'arrêtait.
        assert_eq!(folds.at(6), Some(&Fold { col: 0, last: 7, count: 1, open: false }));
    }
}
