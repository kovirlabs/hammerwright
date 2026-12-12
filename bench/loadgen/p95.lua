-- The 95th percentile next to wrk's own figures ("p95_us: N"), for a plain
-- URL or one with WORD in it (then each request varies, as in vary.lua).
if string.find(wrk.path, "WORD", 1, true) then
  dofile("/scripts/vary.lua")
end
done = function(summary, latency)
  io.write(string.format("p95_us: %d\n", latency:percentile(95.0)))
end
