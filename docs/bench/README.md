# Archived tonic-h3 benchmarks

Use [net-bench](https://github.com/youyuanwu/net-bench) for new benchmarks.
These Azure results measured gRPC byte echo on `Standard_D2s_v5` VMs, not
the Greeter RPC used by net-bench. Compare transports within a run, not
across the two harnesses.

The historical source links below point to the commits that published each
set of reports. See each report for the revision recorded during the run.

## 2026-07-25

TCP/TLS, Quinn, MsQuic, s2n-quic and Quiche (`quiche-h3` 0.0.3).

- [Same zone](results/results-same-zone-d2s_v5-20260725.md)
- [Cross zone](results/results-cross-zone-d2s_v5-20260725.md)
- [Cross region](results/results-cross-region-d2s_v5-20260725.md)
- [Original scenarios](https://github.com/youyuanwu/tonic-h3/blob/949f04c9ac228eed2fcbe2d9842e55a196241ea6/tests/infra/ansible/scenarios.yml)
  and [run procedure](https://github.com/youyuanwu/tonic-h3/blob/949f04c9ac228eed2fcbe2d9842e55a196241ea6/docs/bench/run-procedure.md)

## 2026-07-23

TCP/TLS, Quinn, MsQuic and s2n-quic, before Quiche joined the full matrix.

- [Same zone](results/archive/results-same-zone-d2s_v5-20260723.md)
- [Cross zone](results/archive/results-cross-zone-d2s_v5-20260723.md)
- [Cross region](results/archive/results-cross-region-d2s_v5-20260723.md)
- [Original scenarios](https://github.com/youyuanwu/tonic-h3/blob/12af6ea7deedf7ce476b7fa809f8b583f4300d5f/tests/infra/ansible/scenarios.yml)
  and [run procedure](https://github.com/youyuanwu/tonic-h3/blob/12af6ea7deedf7ce476b7fa809f8b583f4300d5f/docs/bench/run-procedure.md)
