// Written by core/crates/gui/tests/dto_samples.rs, which says what it is for. Do not edit.
import type {
  BitSlice,
  ConeLimits,
  Loaded,
  MarkerValue,
  NameRefDto,
  ProbeResponse,
  Projection,
  SchematicGraph,
  ScopeLod,
  SignalEntry,
  SignalQuery,
  SignalValues,
  SourceFile,
  StartupArgs,
  TraceStep,
  TraceTimescale,
  TreeNode,
} from "./types";

[
  {"errors":1,"messages":"a.sv:1:1: error: x"},
] satisfies Omit<Loaded, "top">[];

[
  {"root":"top","nodes":[{"id":2,"kind":"Comb","label":"c","path":"top.c","expandable":false,"ports":[]},{"id":2,"kind":"Comb","label":"c","path":"top.c","expandable":false,"ports":[{"id":1,"name":"d","side":"west","path":"top.d","role":"clk"},{"id":1,"name":"d","side":"west","path":"top.d","role":"reset"},{"id":1,"name":"d","side":"west","path":"top.d","role":"enable"},{"id":1,"name":"d","side":"west","path":"top.d","role":"addr"},{"id":1,"name":"d","side":"west","path":"top.d","role":"din"},{"id":1,"name":"d","side":"west","path":"top.d","role":"dout"},{"id":1,"name":"d","side":"west","path":"top.d","role":"write"},{"id":1,"name":"d","side":"west","path":"top.d","role":"read"},{"id":1,"name":"d","side":"west","path":"top.d","role":"sel"},{"id":1,"name":"d","side":"west","path":"top.d","role":"inv"},{"id":1,"name":"d","side":"east","path":"top.d","width":"[31:0]","bundle":true,"dangling":true,"constant":"1'b0","more":3,"stub":"clk"}],"module":"m","constant":"32'd0","modport":"mem","parent":1,"memDepth":512,"memWidth":32,"initSource":"a.hex","arrayCount":64,"gateCount":512}],"edges":[{"id":0,"source":1,"target":2},{"id":0,"source":1,"target":2,"net":"bus.valid","net_path":"top.bus.valid","constant":"1'b0"}],"truncated":true,"stubbedNets":[{"name":"clk","path":"top.clk","fanout":64}],"foldedArrays":[{"label":"g_tile[0..63]","path":"top.g_tile","count":64}],"collapsedBlocks":[{"label":"comb","path":"top.c","gates":512}]},
] satisfies SchematicGraph[];

[
  {"anchor":{"id":1,"path":"top.a","kind":"Var"},"source":null,"wave":{"in_trace":true,"var_ref":1,"signal_ref":2,"full_name":"tb.a"},"alternatives":[]},
  {"anchor":{"id":1,"path":"top.a","kind":"Var"},"source":{"file":0,"path":"a.sv","line":1,"end_line":2,"col":3,"offset":4,"end_offset":5},"mapped_source":{"file":0,"path":"a.sv","line":1,"end_line":2,"col":3,"offset":4,"end_offset":5},"wave":{"in_trace":true,"var_ref":1,"signal_ref":2,"full_name":"tb.a","enum_map":[{"name":"IDLE","value":0}]},"alternatives":[{"id":1,"path":"top.a","kind":"Var"}]},
] satisfies ProbeResponse[];

[
  {"id":0,"path":"a.sv"},
  {"id":0,"path":"a.sv","language":"cpp"},
] satisfies SourceFile[];

[
  {"line":1,"col":2,"len":3,"cls":"signal"},
] satisfies NameRefDto[];

[
  {"label":"a","path":"top.a","module":"m","expandable":true,"children":[{"label":"a","path":"top.a","expandable":true,"children":[]}]},
] satisfies TreeNode[];

[
  {"path":"top.a","name":"a","kind":"Port","in_trace":true},
  {"path":"top.a","name":"a","kind":"Net","in_trace":true},
  {"path":"top.a","name":"a","kind":"Var","in_trace":true},
  {"path":"top.a","name":"a","kind":"Memory","width":"[31:0]","in_trace":true},
] satisfies SignalEntry[];

[
  {"kind":"bits","times":[0],"values":["1"]},
  {"kind":"real","times":[0],"values":["1.5"]},
  {"kind":"string","times":[0],"values":["a"]},
  {"kind":"event","times":[0],"values":[""]},
] satisfies SignalValues[];

[
  {"factor":1,"unit":"ns"},
] satisfies TraceTimescale[];

[
  {"filelist":"a.f","top":"top","incdirs":["inc"],"trace":"a.vcd","src_root":"."},
] satisfies StartupArgs[];

[
  {"depth":1,"dir":"in","fanout":2,"path":"top.a"},
  {"dir":"out","path":"top.a"},
  {"dir":"inout","path":"top.a"},
] satisfies TraceStep[];

[
  {"boxes":9,"depth":7,"fanout":8},
  {},
] satisfies ConeLimits[];

[
  "process-level",
  "gate-level",
] satisfies Projection[];

[
  {"kind":"bits","value":"1010","prev":"0000"},
  {"kind":"real","value":"1.5"},
] satisfies MarkerValue[];

[
  {"hi":7,"lo":0},
] satisfies BitSlice[];

[
  {"signalRef":1},
  {"signalRef":2,"slice":{"hi":7,"lo":0}},
] satisfies SignalQuery[];

[
  {"arrayFold":12,"expandedArrays":["top.g_tile"],"expandedBlocks":["top.comb0"],"expandedNets":["top.clk"],"gateBudget":500,"globalFanout":24},
  {},
] satisfies ScopeLod[];
