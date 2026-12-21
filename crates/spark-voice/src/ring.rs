//! Ring buffer SPSC (um produtor, um consumidor) de `f32`, sem locks e sem alocação após `new`.
//!
//! Cada posição é um `AtomicU32` com os bits do `f32`; os índices usam Release/Acquire, então o
//! consumidor só enxerga amostras já totalmente escritas. Seguro (sem `unsafe`) e usável dentro de
//! callbacks de áudio em tempo real.
//!
//! Contrato: no máximo uma thread chama `push_slice` e no máximo uma (por vez) chama
//! `pop_into`/`clear_consumer`. `len` pode ser chamado de qualquer thread.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub struct Ring {
    buf: Box<[AtomicU32]>,
    mask: usize,
    head: AtomicUsize, // próxima leitura (consumidor)
    tail: AtomicUsize, // próxima escrita (produtor)
}

impl Ring {
    /// `capacity` é arredondada para a próxima potência de dois.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(2).next_power_of_two();
        Self {
            buf: (0..cap).map(|_| AtomicU32::new(0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Amostras disponíveis para leitura.
    pub fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    #[allow(dead_code)] // par de `len` (clippy::len_without_is_empty); usado nos testes
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Produtor: escreve quantas couberem; devolve quantas escreveu.
    pub fn push_slice(&self, data: &[f32]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let free = self.capacity() - tail.wrapping_sub(head);
        let n = free.min(data.len());
        for (i, s) in data[..n].iter().enumerate() {
            self.buf[tail.wrapping_add(i) & self.mask].store(s.to_bits(), Ordering::Relaxed);
        }
        self.tail.store(tail.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumidor: lê até `out.len()` amostras; devolve quantas leu (o resto de `out` não é tocado).
    pub fn pop_into(&self, out: &mut [f32]) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let n = tail.wrapping_sub(head).min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(self.buf[head.wrapping_add(i) & self.mask].load(Ordering::Relaxed));
        }
        self.head.store(head.wrapping_add(n), Ordering::Release);
        n
    }

    /// Índice (absoluto, cresce sempre) da próxima escrita. Qualquer thread pode ler.
    pub fn tail(&self) -> usize {
        self.tail.load(Ordering::Acquire)
    }

    /// Como [`pop_into`](Self::pop_into), mas primeiro pula (descarta) tudo antes do índice
    /// `valid_from`. É assim que se "limpa" o ring sem que outra thread escreva `head`: quem quer
    /// descartar publica `valid_from = tail()` e o consumidor, o único que escreve `head`, avança.
    pub fn pop_from(&self, out: &mut [f32], valid_from: usize) -> usize {
        let mut head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let avail = tail.wrapping_sub(head);
        if tail.wrapping_sub(valid_from) < avail {
            head = valid_from; // há amostras mortas antes de `valid_from`
        }
        let n = tail.wrapping_sub(head).min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(self.buf[head.wrapping_add(i) & self.mask].load(Ordering::Relaxed));
        }
        self.head.store(head.wrapping_add(n), Ordering::Release);
        n
    }

    /// Amostras vivas: as escritas a partir de `valid_from` e ainda não lidas.
    pub fn len_from(&self, valid_from: usize) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        let avail = tail.wrapping_sub(head);
        avail.min(tail.wrapping_sub(valid_from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn push_pop_wraps_and_respects_capacity() {
        let r = Ring::new(8);
        assert_eq!(r.capacity(), 8);
        assert_eq!(r.push_slice(&[1.0; 10]), 8); // só cabem 8
        assert_eq!(r.len(), 8);
        let mut out = [0.0; 5];
        assert_eq!(r.pop_into(&mut out), 5);
        assert_eq!(r.push_slice(&[2.0; 3]), 3); // dá a volta
        let mut all = [0.0; 16];
        assert_eq!(r.pop_into(&mut all), 6);
        assert_eq!(&all[..3], &[1.0; 3]);
        assert_eq!(&all[3..6], &[2.0; 3]);
        assert!(r.is_empty());
    }

    #[test]
    fn valid_from_discards_without_writing_head_from_outside() {
        let r = Ring::new(16);
        r.push_slice(&[0.5; 9]);
        let vf = r.tail(); // "stop": tudo até aqui está morto
        assert_eq!(r.len_from(vf), 0);
        assert_eq!(r.len(), 9, "head só é movido pelo consumidor");
        r.push_slice(&[0.7; 3]);
        assert_eq!(r.len_from(vf), 3);
        let mut out = [0.0; 8];
        assert_eq!(r.pop_from(&mut out, vf), 3);
        assert_eq!(&out[..3], &[0.7; 3]);
        assert!(r.is_empty());
        // valid_from antigo não regride o head
        r.push_slice(&[0.9; 2]);
        assert_eq!(r.pop_from(&mut out, vf), 2);
    }

    #[test]
    fn spsc_threads_preserve_order() {
        let r = Arc::new(Ring::new(64));
        let total = 50_000usize;
        let prod = {
            let r = r.clone();
            std::thread::spawn(move || {
                let mut next = 0usize;
                while next < total {
                    let chunk: Vec<f32> =
                        (next..(next + 37).min(total)).map(|i| i as f32).collect();
                    let mut off = 0;
                    while off < chunk.len() {
                        off += r.push_slice(&chunk[off..]);
                        std::thread::yield_now();
                    }
                    next += chunk.len();
                }
            })
        };
        let mut expect = 0usize;
        let mut buf = [0.0f32; 23];
        while expect < total {
            let n = r.pop_into(&mut buf);
            for v in &buf[..n] {
                assert_eq!(*v, expect as f32);
                expect += 1;
            }
            std::thread::yield_now();
        }
        prod.join().unwrap();
    }
}
