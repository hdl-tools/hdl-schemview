// macro_calls: code that comes from macros, to check which node a click on a call
// selects (#345). This header is longer than the expanded text of any macro below, so a
// position counted from the start of that text would land in here.

// A register with reset and enable, in the style of PULP's `FFLARN.
`define FFRE(q, d, en, rv, clk, rst_n) \
  always_ff @(posedge clk or negedge rst_n) \
    if (!rst_n) q <= rv; \
    else if (en) q <= d;

// A register together with the logic for its next value.
`define TOGGLE(q, t, clk) \
  logic q``_next; \
  assign q``_next = q ^ t; \
  always_ff @(posedge clk) q <= q``_next;

`define INVERTER(name) \
  module name(input logic i, output logic o); assign o = ~i; endmodule

// An instance together with a helper signal, whose name sorts before the instance's.
`define INVERT(name, x, y) \
  logic a_``y; \
  inv name(.i(x), .o(a_``y)); \
  assign y = a_``y;

// A register in a block of its own.
`define BLOCK_FF(name, q, d, clk) \
  if (1) begin : name \
    always_ff @(posedge clk) q <= d; \
  end

`INVERTER(inv)

module macro_calls (
    input  logic clk,
    input  logic rst_n,
    input  logic en,
    input  logic a,
    output logic q,
    output logic r,
    output logic s,
    output logic t,
    output logic v,
    output logic w
);
  `FFRE(q, a, en, 1'b0, clk, rst_n)
  `FFRE(r, q, en, 1'b1, clk, rst_n)
  `TOGGLE(s, r, clk)
  inv u_inv(.i(s), .o(t));
  `INVERT(u_v, t, v)
  `BLOCK_FF(g_w, w, v, clk)
endmodule
