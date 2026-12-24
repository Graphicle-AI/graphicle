//! Generated files, for the tests that show that no single file ends a run
//! or the program: files nested thousands of levels deep in every language
//! and format that is read, chains of files and declarations that name each
//! other, and ordinary samples with cuts and swapped delimiters. Shared by
//! tests/deep_files.rs here and in the memory library.
//!
//! A stack overflow, an assertion in a C scanner or a refused allocation
//! ends the whole process, so the cases run in a child process
//! ([`survivors`]): the test program starts itself again for the one test
//! that calls [`child`], and starts it once more behind a case that ended it.
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

/// One generated project: `(relative path, text)`; the first file is the one
/// the case is about.
pub type Files = Vec<(String, String)>;

pub struct Case {
    pub name: String,
    pub files: Box<dyn Fn() -> Files + Send + Sync>,
}

impl Case {
    fn new(name: impl Into<String>, files: impl Fn() -> Files + Send + Sync + 'static) -> Self {
        Self {
            name: name.into(),
            files: Box::new(files),
        }
    }
    fn one(file: &str, name: &str, text: impl Fn() -> String + Send + Sync + 'static) -> Self {
        let path = file.to_string();
        Self::new(format!("{file}: {name}"), move || {
            vec![(path.clone(), text())]
        })
    }
}

/// A small ordinary file of every language and format that is read.
pub const SAMPLES: &[(&str, &str)] = &[
    (
        "m.py",
        "import os\nfrom pkg.mod import f as g, h\n\nclass A(B):\n    \"\"\"Doc.\"\"\"\n    def m(self, x=1):\n        return g(x)[0]({'a': [h(1), f\"{x}\"]})\n",
    ),
    (
        "m.js",
        "import a, { b as c } from 'react';\nexport * from './n';\nconst { d, e: [f] } = require('x');\nclass A extends B { m(x) { return `t${c(x)}`; } }\nexport default () => a.b.c(d)[1];\n",
    ),
    (
        "m.jsx",
        "import React from 'react';\nexport function App({ a }) { return <div className=\"x\">{a.map(b => <C key={b}/>)}</div>; }\n",
    ),
    (
        "m.ts",
        "import type { T } from '@s/pkg';\nexport interface I<K extends T> { a: Map<string, K[]>; }\nexport class A implements I<T> { constructor(private x: T) {} f(): void { this.x.g(); } }\n",
    ),
    (
        "m.tsx",
        "import * as R from 'react';\ntype P = { a: number };\nexport const App: R.FC<P> = ({ a }) => <b>{a}</b>;\n",
    ),
    (
        "m.go",
        "package m\n\nimport (\n\tx \"example.com/x\"\n\t\"fmt\"\n)\n\ntype I interface{ M() }\ntype S struct{ I; a map[string][]int }\n\nfunc (s *S) M() { fmt.Println(x.F(s.a[\"k\"])) }\n",
    ),
    (
        "m.rs",
        "use crate::a::{b, c as d};\nmod n { pub fn f() {} }\npub struct S<T>(Vec<T>);\nimpl<T: Clone> S<T> { fn g(&self) -> Option<T> { match self.0.first() { Some(x) => Some(x.clone()), None => { d(b!(1)); None } } } }\n",
    ),
    (
        "M.java",
        "package p;\nimport java.util.*;\npublic class M<T extends A> extends B implements C {\n  private Map<String, List<T>> a;\n  @Override public void f(int x) { this.a.get(\"k\").forEach(y -> g(y)); }\n}\n",
    ),
    (
        "m.groovy",
        "class A { def f(x) { x.each { println \"${it}\" } } }\n",
    ),
    (
        "m.c",
        "#include \"m.h\"\n#define F(x) ((x)+1)\nstruct S { int a[3]; struct S *n; };\nstatic int f(struct S *s) { return s->n ? f(s->n) : F(s->a[0]); }\n",
    ),
    (
        "m.cpp",
        "#include <vector>\n#if A\nnamespace n { template <class T> class C : public B<T> { public: std::vector<T> v; void f() const { v.at(0)->g(); } }; }\n#endif\nint C<int>::h() { return (*this)(1); }\n",
    ),
    (
        "m.rb",
        "require 'x'\nmodule N\n  class A < B\n    attr_reader :a\n    def f(x) = x.map { |y| \"#{y}\" }\n    TEXT = <<~EOS\n      hi\n    EOS\n  end\nend\n",
    ),
    (
        "M.cs",
        "using System;\nnamespace N {\n  public class M<T> : B where T : C {\n    public string P => $\"{F(1)} {{x}}\";\n    void F(int a) { new A().G<T>(x => x.Y?.Z); }\n  }\n}\n",
    ),
    (
        "m.kt",
        "package p\nimport a.b.C\nclass M(val a: C) : B() {\n  fun f(x: Int?): List<Int> = a.g { it + 1 }?.let { listOf(x!!) } ?: emptyList()\n}\n",
    ),
    (
        "m.scala",
        "package p\nimport a.{B, C => D}\nobject M extends B { def f[T](x: T): Option[T] = x match { case y: D => Some(y); case _ => None } }\n",
    ),
    (
        "m.php",
        "<?php\nnamespace N;\nuse A\\B;\nclass M extends B { private ?B $a; function f(array $x): string { return $this->a?->g(\"{$x['k']}\") . <<<EOT\nhi $x[0]\nEOT; } }\n",
    ),
    (
        "m.blade.php",
        "@extends('layout')\n@section('a')\n  @foreach($x as $y) {{ $y->z }} @endforeach\n  @include('b.c')\n@endsection\n",
    ),
    (
        "m.swift",
        "import Foundation\nclass M: B { var a: [String: Int]? = nil\n  func f(_ x: Int) -> Int { return a?[\"k\"] ?? g { $0 + 1 } } }\n",
    ),
    (
        "m.lua",
        "local x = require('a.b')\nlocal M = { a = { 1, 2 } }\nfunction M:f(y) return x.g(function() return y end) end\nreturn M\n",
    ),
    (
        "m.zig",
        "const std = @import(\"std\");\npub const S = struct { a: u8, pub fn f(self: S) void { std.debug.print(\"{}\", .{self.a}); } };\n",
    ),
    (
        "m.ps1",
        "function Get-A { param([string]$X) $X | ForEach-Object { \"$($_.Name)\" } }\nGet-A -X @{ a = @(1, 2) }\n",
    ),
    (
        "m.ex",
        "defmodule M do\n  use A\n  def f(%{a: x} = y), do: x |> g(fn z -> \"#{z}\" end)\nend\n",
    ),
    (
        "m.erl",
        "-module(m).\n-export([f/1]).\nf(X) when X > 0 -> case g:h(X) of {ok, Y} -> [Y | f(X - 1)]; _ -> #{a => 1} end.\n",
    ),
    (
        "m.m",
        "#import \"M.h\"\n@interface M : B <P>\n@property (nonatomic) NSString *a;\n@end\n@implementation M\n- (void)f:(int)x { [self.a g:^{ return [[A alloc] init]; }]; }\n@end\n",
    ),
    (
        "m.jl",
        "module M\nusing A: b\nstruct S{T} <: C\n  a::Vector{T}\nend\nf(x) = map(y -> \"$(y)\", x.a)\nend\n",
    ),
    (
        "m.f90",
        "module m\n  use a, only: b\ncontains\n  subroutine f(x)\n    integer :: x(3)\n    if (x(1) > 0) then\n      call g(x)\n    end if\n  end subroutine\nend module\n",
    ),
    (
        "m.vue",
        "<template><A v-if=\"x\">{{ y }}</A></template>\n<script setup lang=\"ts\">\nimport A from './A.vue';\nconst x = f<number>(1);\n</script>\n",
    ),
    (
        "m.svelte",
        "<script>\n  import A from './A.svelte';\n  export let x = 1;\n</script>\n{#if x}<A on:click={() => f(x)} />{/if}\n",
    ),
    (
        "m.astro",
        "---\nimport A from './A.astro';\nconst x = `a${1}`;\n---\n<A x={x}>{[1].map(y => <b>{y}</b>)}</A>\n",
    ),
    (
        "m.ejs",
        "<% if (a) { %><b><%= f(a) %></b><% } %><script>var x = <%- y %>;</script>\n",
    ),
    (
        "m.dart",
        "import 'a.dart' as a;\nclass M<T> extends B with C { final Map<String, T>? x; M(this.x); void f() { a.g(() => \"${x!['k']}\"); } }\n",
    ),
    (
        "m.ml",
        "open A\n(* a (* b *) *)\nmodule M = struct type t = { a : int list } let f x = match x with [] -> 0 | y :: _ -> g y {|q|} end\n",
    ),
    (
        "m.mli",
        "val f : int -> (int list -> t)\nmodule type S = sig type t end\n",
    ),
    (
        "m.lisp",
        "#| a |#\n(defpackage :m (:use :cl))\n(defclass a (b) ((x :initarg :x)))\n(defun f (x) (let ((y `(,x ,@(g x)))) (loop for z in y collect z)))\n",
    ),
    (
        "m.v",
        "`include \"a.vh\"\nmodule m #(parameter W = 8) (input wire [W-1:0] a, output reg b);\n  sub #(.T(x#(y))) u0 (.a(a), .b(b));\n  always @(posedge a) begin if (a[0]) b <= 1; end\nendmodule\n",
    ),
    (
        "m.sql",
        "CREATE TABLE a (id INT PRIMARY KEY, b TEXT REFERENCES c(id));\nCREATE VIEW v AS SELECT * FROM (SELECT id FROM a JOIN c ON a.b = c.id) x;\nCREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN (SELECT 1 FROM v); END; $$ LANGUAGE plpgsql;\n",
    ),
    (
        "m.pas",
        "unit M;\ninterface\nuses A;\ntype T = class(B) procedure F(x: Integer); end;\nimplementation\nprocedure T.F(x: Integer);\nbegin\n  if x > 0 then begin G(x); end;\nend;\nend.\n",
    ),
    (
        "m.dfm",
        "object Form1: TForm1\n  Caption = 'a'\n  object B: TButton\n    OnClick = BClick\n  end\nend\n",
    ),
    (
        "m.lpk",
        "<CONFIG><Package><Name Value=\"m\"/><RequiredPkgs><Item1><PackageName Value=\"a\"/></Item1></RequiredPkgs></Package></CONFIG>\n",
    ),
    (
        "m.sh",
        "source ./a.sh\nf() {\n  local x=\"$(g \"${1:-a}\")\"\n  if [[ $x == y ]]; then cat <<EOF\n$x\nEOF\n  fi\n}\nf \"$@\" | while read -r l; do echo $((l + 1)); done\n",
    ),
    (
        "m.json",
        "{\"$schema\": \"x\", \"a\": {\"b\": [1, {\"c\": null}]}, \"extends\": \"./b\"}\n",
    ),
    (
        "package.json",
        "{\"name\": \"m\", \"version\": \"1.2.3\", \"exports\": {\".\": {\"import\": \"./dist/m.js\"}}, \"dependencies\": {\"a\": \"^1.0.0\"}}\n",
    ),
    (
        "tsconfig.json",
        "{ // c\n \"extends\": \"./base\", \"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"@/*\": [\"src/*\"],}}}\n",
    ),
    (
        "pyproject.toml",
        "[project]\nname = \"m\"\nversion = \"1.0\"\ndependencies = [\"a>=1.0,<2; python_version > '3'\", \"b[c]==1.*\"]\n[tool.poetry.dependencies]\nd = {version = \"~1.2\", extras = [\"e\"]}\n",
    ),
    (
        "setup.cfg",
        "[metadata]\nname = m\nversion = 1.0\n[options]\ninstall_requires =\n    a>=1\n    b[c]\n",
    ),
    (
        "go.mod",
        "module example.com/m\n\ngo 1.22\n\nrequire (\n\texample.com/x v1.2.3 // indirect\n)\nreplace example.com/x => ../x\n",
    ),
    (
        "pom.xml",
        "<project><groupId>g</groupId><artifactId>m</artifactId><dependencies><dependency><groupId>a</groupId><artifactId>b</artifactId></dependency></dependencies></project>\n",
    ),
    (
        "apm.yml",
        "name: m\nversion: 1.0.0\ndependencies:\n  apm:\n    - a/b#v1\n",
    ),
    (
        "m.yaml",
        "apiVersion: v1\nkind: Service\nmetadata: &m\n  name: a\nspec:\n  - {a: 1, b: [x, *m]}\n  - <<: *m\n    run: |\n      f x\n",
    ),
    (
        "m.toml",
        "[a.b]\nc = [1, {d = \"e\"}]\n[[f]]\ng.h = 1979-05-27\n",
    ),
    (
        "m.tf",
        "module \"a\" {\n  source = \"./b\"\n  c = [for x in var.y : \"${x.z}-${lower(\"w\")}\" if x.on]\n  d = <<-EOT\n    hi ${var.q}\n  EOT\n}\n",
    ),
    (
        "m.dm",
        "/obj/a\n\tvar/b = 1\n\tproc/f(x)\n\t\tif(x)\n\t\t\treturn \"[g(x)]\"\n",
    ),
    (
        "m.sol",
        "pragma solidity ^0.8.0;\nimport \"./A.sol\";\ncontract M is A, B { mapping(address => uint[]) a; function f(uint x) public returns (uint) { return a[msg.sender][x] + super.f(x); } }\n",
    ),
    (
        "m.r",
        "library(a)\nf <- function(x, ...) { x$y[[1]](g(x)) %>% h() }\nM <- setRefClass('M', methods = list(n = function() 1))\n",
    ),
    (
        "m.vb",
        "Imports System\nNamespace N\n  Public Class M\n    Inherits B\n    Public Sub F(x As List(Of Integer))\n      Me.G(Function(y) y + 1)\n    End Sub\n  End Class\nEnd Namespace\n",
    ),
    (
        "m.cls",
        "public with sharing class M extends B {\n  @AuraEnabled public static List<Account> f(Id x) { return [SELECT Id FROM Account WHERE Id = :x]; }\n}\n",
    ),
    (
        "m.trigger",
        "trigger T on Account (before insert) { for (Account a : Trigger.new) { M.f(a.Id); } }\n",
    ),
    (
        "m.cob",
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. M.\n       PROCEDURE DIVISION.\n       A-PARA.\n           PERFORM B-PARA.\n           CALL 'X' USING Y.\n       B-PARA.\n           IF A = 1 THEN DISPLAY 'x' END-IF.\n",
    ),
    (
        "m.liquid",
        "{% render 'a', b: c %}\n{% for x in y %}{{ x.z | f: 'g' }}{% endfor %}\n{% schema %}{\"name\": \"m\", \"settings\": [{\"id\": \"a\", \"type\": \"text\"}]}{% endschema %}\n",
    ),
    (
        "m.css",
        "@import url('a.css');\n.a > .b:not(.c) { color: rgb(1 2 3 / calc(1px + var(--d))); }\n@media (min-width: 1px) { .e { top: 0 } }\n",
    ),
    (
        "m.robot",
        "*** Settings ***\nLibrary    A\n*** Test Cases ***\nT\n    Log    ${x}[0]\n    IF    ${y}    K    1\n*** Keywords ***\nK\n    [Arguments]    ${z}\n    RETURN    ${{ z }}\n",
    ),
    (
        "m.razor",
        "@page \"/a\"\n@using N.O\n@inherits B<T>\n<A X=\"@(y.Z)\">@foreach (var i in y) { <b>@i</b> }</A>\n@code { [Parameter] public int P { get; set; } void F() { G(); } }\n",
    ),
    (
        "m.sln",
        "Microsoft Visual Studio Solution File, Format Version 12.00\nProject(\"{A}\") = \"M\", \"M\\M.csproj\", \"{B}\"\n\tProjectSection(ProjectDependencies) = postProject\n\t\t{C} = {C}\n\tEndProjectSection\nEndProject\n",
    ),
    (
        "m.slnx",
        "<Solution><Project Path=\"M/M.csproj\"><BuildDependency Project=\"N/N.csproj\"/></Project></Solution>\n",
    ),
    (
        "m.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"><ItemGroup><ProjectReference Include=\"..\\N\\N.csproj\"/><PackageReference Include=\"A\" Version=\"1\"/></ItemGroup></Project>\n",
    ),
    (
        "M.xaml",
        "<Window x:Class=\"N.M\" xmlns:x=\"y\" DataContext=\"{Binding A, Converter={StaticResource B}}\"><Button Click=\"F\" Name=\"c\"/></Window>\n",
    ),
    (
        "m.md",
        "---\ntitle: a\ntags: [b, c]\n---\n# A\n\nSee [b](m.py#L1) and [[c]] `f()`.\n\n> q\n> - x\n>   1. y\n\n```py\nf(1)\n```\n\n| a | b |\n|---|---|\n| c | *d* |\n",
    ),
    (
        "m.rst",
        "A\n=\n\n:ref:`b` and `c <d_>`_\n\n.. code-block:: py\n\n   f(1)\n",
    ),
    (
        "m.txt",
        "User: Always run the tests first, please.\nAssistant: On 5 May 2026 I ran them.\n",
    ),
    ("m.xml", "<a b=\"c\"><!-- d --><e><![CDATA[f]]></e></a>\n"),
    (
        "m.html",
        "<!doctype html><ul><li><a href=\"b\">c</a></ul><script>f(1)</script>\n",
    ),
    (
        "m.hs",
        "module M (f) where\nimport qualified A.B as C\nclass (Eq a, Show a) => K a where { g :: a -> [a] }\nf x = case x of { Just y -> C.h (\\z -> z + y); _ -> do { a <- b; return a } }\n",
    ),
    (
        "m.cmake",
        "function(f x)\n  if(x)\n    g(\"${${x}}\")\n  endif()\nendfunction()\n",
    ),
    (
        "Dockerfile",
        "FROM a:1 AS b\nRUN <<EOF\nf\nEOF\nCOPY --from=b [\"x\", \"y\"]\n",
    ),
    (
        "Makefile",
        "a: b $(wildcard *.c)\n\t@echo $(call f,$(x))\nifdef y\nz := $(shell g)\nendif\n",
    ),
    (
        "m.mcp.json",
        "{\"mcpServers\": {\"a\": {\"command\": \"b\", \"env\": {\"c\": \"d\"}}}}\n",
    ),
];

/// Pieces that nest in many languages, repeated from the first byte on:
/// `(name, opening, innermost, closing)`.
const PIECES: &[(&str, &str, &str, &str)] = &[
    ("round brackets", "(", "x", ")"),
    ("square brackets", "[", "x", "]"),
    ("braces", "{", "x", "}"),
    ("angle brackets", "a<", "x", ">"),
    ("calls", "f(", "x", ")"),
    ("members", "a.", "b", ""),
    ("elements", "<a>", "x", "</a>"),
    ("lists", "- ", "x", ""),
    ("quotes", "> ", "x", ""),
    ("comments", "/*", "x", "*/"),
];

/// Files that nest `n` levels in one construct of their language, valid when
/// closed: `(file, construct, before, opening, innermost, closing, after)`.
#[rustfmt::skip]
const NESTS: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
    ("p.js", "array pattern", "import r from 'react';\nvar ", "[", "a", "]", "=0;\n"),
    ("p.js", "object pattern", "var ", "{a:", "b", "}", "=0;\n"),
    ("p.js", "parameter pattern", "function f(", "[", "a", "]", "){}\n"),
    ("p.js", "assignment target", "", "a.", "b", "", "=1;\n"),
    ("p.js", "subscripts", "x", "[y", "", "]", "=1;\n"),
    ("p.js", "arrow functions", "let x = ", "(a=", "1", ")=>1", ";\n"),
    ("p.js", "template strings", "let x = ", "`${", "1", "}`", ";\n"),
    ("p.js", "blocks", "function f(){", "if(x){", "y()", "}", "}\n"),
    ("p.js", "call chain", "x", ".f()", "", "", ";\n"),
    ("p.js", "elements", "let x = ", "<a>", "b", "</a>", ";\n"),
    ("p.ts", "types", "let x: ", "Array<", "a", ">", ";\n"),
    ("p.ts", "namespaces", "", "namespace a { ", "let b = 1;", "}", "\n"),
    ("p.ts", "unions", "type A = ", "(a|", "b", ")", ";\n"),
    ("p.tsx", "elements", "let x = ", "<a b={", "1", "}/>", ";\n"),
    ("p.py", "tuple target", "", "(", "a,", "),", " = x\n"),
    ("p.py", "calls", "x = ", "f(", "1", ")", "\n"),
    ("p.py", "lists", "x = ", "[", "1", "]", "\n"),
    ("p.py", "lambda parameters", "x = ", "lambda a=", "1", ":1", "\n"),
    ("p.py", "members", "", "a.", "b", "", " = 1\n"),
    ("p.py", "f strings", "x = ", "f'{", "1", "}'", "\n"),
    ("p.py", "types", "def f(x: ", "list[", "int", "]", "): pass\n"),
    ("p.rs", "tuple pattern", "fn f() { let ", "(", "a", ",)", " = x; }\n"),
    ("p.rs", "use groups", "use ", "a::{", "b", "}", ";\n"),
    ("p.rs", "modules", "", "mod a { ", "fn f() {}", "}", "\n"),
    ("p.rs", "types", "fn f(x: ", "Vec<", "u8", ">", ") {}\n"),
    ("p.rs", "comments", "", "/*", "x", "*/", "\nfn f() {}\n"),
    ("p.rs", "macros", "fn f() { ", "a!(", "1", ")", "; }\n"),
    ("p.go", "types", "package p\nvar x ", "[]", "int", "", "\n"),
    ("p.go", "calls", "package p\nvar x = ", "f(", "1", ")", "\n"),
    ("p.go", "structs", "package p\ntype T ", "struct{ a ", "int", " }", "\n"),
    ("P.java", "classes", "", "class A { ", "int x;", "}", "\n"),
    ("P.java", "types", "class A { ", "List<", "T", ">", " x; }\n"),
    ("P.java", "chains", "class A { int x = a", ".f()", "", "", "; }\n"),
    ("p.c", "declarators", "int ", "(*", "a", ")", ";\n"),
    ("p.c", "conditionals", "", "#if A\n", "int x;\n", "#endif\n", ""),
    ("p.cpp", "templates", "", "A<", "int", ">", " x;\n"),
    ("p.cpp", "namespaces", "", "namespace a { ", "int x;", "}", "\n"),
    ("p.cpp", "chains", "int x = a", ".f()", "", "", ";\n"),
    ("p.rb", "blocks", "", "f { ", "x", " }", "\n"),
    ("p.rb", "interpolation", "x = ", "\"#{", "1", "}\"", "\n"),
    ("p.rb", "modules", "", "module A\n", "", "end\n", ""),
    ("P.cs", "interpolation", "class A { string x = ", "$\"{", "1", "}\"", "; }\n"),
    ("P.cs", "open interpolation", "class A { string x = ", "$\"{", "1", "", ""),
    ("P.cs", "chains", "class A { int x = a", ".F()", "", "", "; }\n"),
    ("P.cs", "namespaces", "", "namespace A { ", "class B {}", "}", "\n"),
    ("P.cs", "types", "class A { ", "List<", "T", ">", " x; }\n"),
    ("p.kt", "lambdas", "val x = ", "f { ", "1", " }", "\n"),
    ("p.kt", "comments", "", "/*", "x", "*/", "\nfun f() {}\n"),
    ("p.kt", "strings", "val x = ", "\"${", "1", "}\"", "\n"),
    ("p.scala", "blocks", "object A { val x = ", "{", "1", "}", " }\n"),
    ("p.scala", "comments", "", "/*", "x", "*/", "\nobject A {}\n"),
    ("p.php", "arrays", "<?php $x = ", "[", "1", "]", ";\n"),
    ("p.php", "closures", "<?php $x = ", "function() { return ", "1", "; }", ";\n"),
    ("p.php", "chains", "<?php $x", "->f()", "", "", ";\n"),
    ("p.swift", "closures", "let x = ", "f { ", "1", " }", "\n"),
    ("p.swift", "comments", "", "/*", "x", "*/", "\nfunc f() {}\n"),
    ("p.swift", "types", "let x: ", "Array<", "Int", ">", "\n"),
    ("p.lua", "functions", "local x = ", "function() return ", "1", " end", "\n"),
    ("p.lua", "tables", "local x = ", "{", "1", "}", "\n"),
    ("p.zig", "structs", "const x = ", "struct { const a = ", "1", "; }", ";\n"),
    ("p.ps1", "blocks", "", "if ($a) { ", "f", " }", "\n"),
    ("p.ps1", "subexpressions", "$x = ", "$(", "1", ")", "\n"),
    ("p.ex", "blocks", "", "if a do\n", "x\n", "end\n", ""),
    ("p.ex", "interpolation", "x = ", "\"#{", "1", "}\"", "\n"),
    ("p.erl", "tuples", "-module(p).\nf() -> ", "{", "1", "}", ".\n"),
    ("p.m", "messages", "@interface A\n@end\nvoid f() { ", "[", "a", " b]", "; }\n"),
    ("p.jl", "blocks", "", "begin\n", "x\n", "end\n", ""),
    ("p.jl", "comments", "", "#=", "x", "=#", "\nf() = 1\n"),
    ("p.f90", "blocks", "program p\n", "if (a) then\n", "x = 1\n", "end if\n", "end program\n"),
    ("p.vue", "elements", "<template>", "<a>", "b", "</a>", "</template>\n<script>\nlet x = 1;\n</script>\n"),
    ("p.svelte", "blocks", "", "{#if a}", "b", "{/if}", "\n"),
    ("p.astro", "template strings", "---\nlet x = ", "`${", "1", "}`", ";\n---\n<a/>\n"),
    ("p.astro", "expressions", "<a>", "{[1].map(b => <c>", "d", "</c>)}", "</a>\n"),
    ("p.dart", "closures", "var x = ", "() => (", "1", ")", ";\n"),
    ("p.dart", "comments", "", "/*", "x", "*/", "\nvoid f() {}\n"),
    ("p.ml", "comments", "", "(*", "x", "*)", "\nlet f x = x\n"),
    ("p.ml", "open comments", "let f x = x\n", "(*", "x", "", ""),
    ("p.ml", "modules", "", "module A = struct ", "let x = 1", " end", "\n"),
    ("p.ml", "functions", "let x = ", "(fun a -> ", "a", ")", "\n"),
    ("p.lisp", "lists", "", "(defun f () ", "x", ")", "\n"),
    ("p.lisp", "comments", "", "#|", "x", "|#", "\n(defun f () 1)\n"),
    ("p.v", "blocks", "module m; always @(*) ", "begin ", "a = 1;", " end", " endmodule\n"),
    ("p.v", "parameters", "module m; ", "a #(", "1", ")", " u0 (); endmodule\n"),
    ("p.sql", "selects", "CREATE VIEW v AS ", "SELECT * FROM (", "SELECT 1", ") a", ";\n"),
    ("p.pas", "blocks", "program P;\nbegin\n", "begin ", "F", " end", ";\nend.\n"),
    ("p.dfm", "objects", "", "object A: B\n", "C = 1\n", "end\n", ""),
    ("p.sh", "substitutions", "x=", "$(", "a", ")", "\n"),
    ("p.sh", "blocks", "", "if a; then ", "b", "; fi", "\n"),
    ("p.json", "objects", "", "{\"a\":", "1", "}", "\n"),
    ("p.json", "commas", "{\"extends\":1", ",", "", "", "}\n"),
    ("p.json", "comments and commas", "{\"extends\":1", ",/**/", "", "", "}\n"),
    ("tsconfig.json", "commas", "{\"extends\":\"./a\"", ",", "", "", "}\n"),
    ("package.json", "exports", "{\"name\":\"a\",\"exports\":", "{\"import\":", "1", "}", "}\n"),
    ("pyproject.toml", "arrays", "x = ", "[", "1", "]", "\n"),
    ("pyproject.toml", "inline tables", "x = ", "{a = ", "1", "}", "\n"),
    ("pyproject.toml", "dotted keys", "", "a.", "b", "", " = 1\n"),
    ("pyproject.toml", "dotted headers", "[", "a.", "b", "", "]\n"),
    ("pom.xml", "elements", "<project>", "<a>", "b", "</a>", "</project>\n"),
    ("p.yaml", "flow sequences", "a: ", "[", "b", "]", "\n"),
    ("p.yaml", "block sequences", "", "- ", "a", "", "\n"),
    ("apm.yml", "block sequences", "", "- ", "a", "", "\n"),
    ("p.tf", "lists", "locals {\n  x = ", "[", "1", "]", "\n}\n"),
    ("p.tf", "templates", "locals {\n  x = ", "\"${", "1", "}\"", "\n}\n"),
    ("p.dm", "lists", "/proc/f()\n\tx = ", "list(", "1", ")", "\n"),
    ("p.sol", "members", "contract A { function f() public { x = a", ".b", "", "", "; } }\n"),
    ("p.sol", "mappings", "contract A { ", "mapping(uint => ", "uint", ")", " x; }\n"),
    ("p.r", "functions", "x <- ", "function(a) (", "1", ")", "\n"),
    ("p.vb", "namespaces", "", "Namespace A\n", "", "End Namespace\n", ""),
    ("p.cls", "blocks", "public class A { void f() { ", "if (x) { ", "y();", " }", " } }\n"),
    ("p.cob", "conditions", "       PROCEDURE DIVISION.\n       A.\n", "           IF A = 1\n", "           DISPLAY 'x'\n", "           END-IF\n", "           .\n"),
    ("p.liquid", "blocks", "", "{% if a %}", "b", "{% endif %}", "\n"),
    ("p.css", "blocks", "", ".a {", "top: 0", "}", "\n"),
    ("p.css", "functions", ".a { top: ", "calc(", "1px", ")", "; }\n"),
    ("p.razor", "blocks", "@code { void F() { ", "if (x) { ", "G();", " }", " } }\n"),
    ("p.razor", "namespaces", "@using ", "A.", "B", "", "\n"),
    ("p.xaml", "elements", "<Window>", "<A>", "b", "</A>", "</Window>\n"),
    ("p.csproj", "elements", "<Project>", "<A>", "b", "</A>", "</Project>\n"),
    ("p.md", "quotes", "", "> ", "# x", "", "\n"),
    ("p.md", "lists", "", "- ", "x", "", "\n"),
    ("p.md", "emphasis", "", "*a ", "x", " a*", "\n"),
    ("p.md", "links", "", "[a", "", "](b)", "\n"),
    ("p.md", "headings", "", "# a\n", "x", "", "\n"),
    ("p.md", "front matter", "---\na: ", "[", "b", "]", "\n---\n# A\n"),
    ("p.html", "elements", "", "<div>", "x", "</div>", "\n"),
    ("p.hs", "applications", "f = ", "(g ", "1", ")", "\n"),
    ("p.hs", "comments", "", "{-", "x", "-}", "\nf = 1\n"),
    ("p.cmake", "variables", "set(x ", "${", "a", "}", ")\n"),
    ("Makefile", "variables", "x := ", "$(a ", "b", ")", "\n"),
    ("Dockerfile", "variables", "FROM a\nRUN ", "${a:-", "b", "}", "\n"),
];

fn repeated(before: &str, open: &str, inner: &str, close: &str, after: &str, n: usize) -> String {
    let size = before.len() + inner.len() + after.len() + n * (open.len() + close.len());
    let mut text = String::with_capacity(size);
    text.push_str(before);
    (0..n).for_each(|_| text.push_str(open));
    text.push_str(inner);
    (0..n).for_each(|_| text.push_str(close));
    text.push_str(after);
    text
}

/// Every construct of [`NESTS`] at each of `depths` levels, closed.
pub fn nested(depths: &[usize]) -> Vec<Case> {
    let mut out = Vec::new();
    for &(file, name, before, open, inner, close, after) in NESTS {
        for &n in depths {
            out.push(Case::one(file, &format!("{name}, {n} levels"), move || {
                repeated(before, open, inner, close, after, n)
            }));
        }
    }
    out
}

/// Manifests whose tables nest by the parts of their keys as well as by
/// their brackets, as far as the parser lets each go.
pub fn dotted_tables() -> Vec<Case> {
    let key = format!("{}a", "a.".repeat(78));
    let mut out = Vec::new();
    for file in ["pyproject.toml", "Cargo.toml"] {
        for tables in [1, 7, 26, 78] {
            let key = key.clone();
            let name = format!("{file}: {tables} inline tables with dotted keys");
            out.push(Case::new(name, move || {
                let open = format!("{{{key} = ");
                let before = format!("[{key}]\n{key} = ");
                let manifest = repeated(&before, &open, "1", "}", "\n", tables);
                // A crate's sources ask its manifest for the crate's name.
                let source = "use other::g;\npub fn f() { g(); other::h(); }\n";
                vec![
                    (file.to_string(), manifest),
                    ("lib.rs".to_string(), source.to_string()),
                ]
            }));
        }
        out.push(Case::one(file, "arrays of tables in one another", || {
            (1..80)
                .map(|n| format!("[[a{}]]\n", ".a".repeat(n - 1)))
                .collect()
        }));
    }
    out
}

/// Blocks that hold `count` statements `levels` deep: what climbs from each
/// statement to the root takes the product of both.
pub fn long_blocks(levels: usize, count: usize) -> Vec<Case> {
    let blocks = [
        "blocks",
        "namespaces",
        "modules",
        "classes",
        "closures",
        "lambdas",
    ];
    NESTS
        .iter()
        .filter(|nest| blocks.contains(&nest.1))
        .map(|&(file, name, before, open, inner, close, after)| {
            let name = format!("{name}, {levels} levels around {count} lines");
            Case::one(file, &name, move || {
                let lines = format!("{inner}\n").repeat(count);
                repeated(before, open, &lines, close, after, levels)
            })
        })
        .collect()
}

/// Every piece of [`PIECES`] `n` levels deep in a file of every kind, from
/// its first byte on, closed (`closed`) or cut at the innermost level.
pub fn pieces(n: usize, closed: bool) -> Vec<Case> {
    let mut out = Vec::new();
    for &(file, _) in SAMPLES {
        for &(name, open, inner, close) in PIECES {
            let state = if closed { "closed" } else { "open" };
            out.push(Case::one(
                file,
                &format!("{state} {name}, {n} levels"),
                move || repeated("", open, inner, if closed { close } else { "" }, "\n", n),
            ));
        }
    }
    out
}

/// Declarations and files that name each other in a chain or a ladder `n`
/// steps long, texts whose readers follow them, and values taken from a file
/// as a size or a number.
pub fn chains(n: usize) -> Vec<Case> {
    let mut out = vec![
        Case::new("a chain of embedded Go interfaces", move || {
            let mut text = "package p\n\ntype I0 interface{ M() }\n".to_string();
            (1..n).for_each(|i| text.push_str(&format!("type I{i} interface{{ I{} }}\n", i - 1)));
            text.push_str(&format!("type Top interface{{ I{}; N() }}\n", n - 1));
            text.push_str("type S struct{}\n\nfunc (s S) M() {}\nfunc (s S) N() {}\n");
            vec![("chain.go".into(), text)]
        }),
        Case::new("a ladder of embedded Go interfaces", || {
            let mut text =
                "package p\n\ntype A0 interface{ M() }\ntype B0 interface{ N() }\n".to_string();
            for i in 1..60 {
                let j = i - 1;
                text.push_str(&format!("type A{i} interface{{ A{j}; B{j}; X{i}() }}\ntype B{i} interface{{ A{j}; B{j}; Y{i}() }}\n"));
            }
            text.push_str("type S struct{}\n\nfunc (s S) M() {}\n");
            vec![("ladder.go".into(), text)]
        }),
        Case::new("a chain of JavaScript re-exports", move || {
            let count = n.min(5000);
            let mut text = "export const a0 = 1;\n".to_string();
            (1..count).for_each(|i| {
                text.push_str(&format!("export {{ a{} as a{i} }} from './m';\n", i - 1))
            });
            vec![
                ("m.js".into(), text),
                (
                    "n.js".into(),
                    format!(
                        "import {{ a{} }} from './m';\nexport function f() {{ return a{0}(); }}\n",
                        count - 1
                    ),
                ),
            ]
        }),
        Case::new("a ladder of JavaScript star exports", || {
            let mut files = vec![(
                "n.js".to_string(),
                "import { x } from './a29';\nexport function f() { return x(); }\n".to_string(),
            )];
            for i in 0..30 {
                let text = if i == 0 {
                    "export const y = 1;\n".to_string()
                } else {
                    format!("export * from './a{0}';\nexport * from './b{0}';\n", i - 1)
                };
                files.push((format!("a{i}.js"), text.clone()));
                files.push((format!("b{i}.js"), text));
            }
            files
        }),
        Case::new("a chain of Python re-exports", move || {
            let count = n.min(2500);
            let mut files = vec![
                (
                    "n.py".to_string(),
                    format!("from m{} import f\n\ndef g():\n    return f()\n", count - 1),
                ),
                ("m0.py".to_string(), "def f():\n    return 1\n".to_string()),
            ];
            files.extend(
                (1..count).map(|i| (format!("m{i}.py"), format!("from m{} import f\n", i - 1))),
            );
            files
        }),
        Case::new("a chain of Solidity contracts", move || {
            let count = n.min(6000);
            let mut text = "contract C0 { function f() public {} }\n".to_string();
            (1..count).for_each(|i| {
                text.push_str(&format!(
                    "contract C{i} is C{} {{ function g{i}() public {{ super.f(); }} }}\n",
                    i - 1
                ))
            });
            vec![("chain.sol".into(), text)]
        }),
        Case::new("a chain of TypeScript configurations", move || {
            let count = n.min(4000);
            let mut files = vec![
                (
                    "n.ts".to_string(),
                    "import { x } from '@/a';\nx();\n".to_string(),
                ),
                (
                    "tsconfig.json".to_string(),
                    "{\"extends\":\"./t1.json\"}".to_string(),
                ),
            ];
            files.extend((1..count).map(|i| {
                (
                    format!("t{i}.json"),
                    format!("{{\"extends\":\"./t{}.json\"}}", i + 1),
                )
            }));
            files
        }),
        Case::new("a chain of Python assignments", move || {
            let mut text = "def f(): pass\na0 = f\n".to_string();
            (1..n).for_each(|i| text.push_str(&format!("a{i} = a{}\n", i - 1)));
            text.push_str(&format!("a{}()\n", n - 1));
            vec![("names.py".into(), text)]
        }),
        Case::new("an import path of many folders", move || {
            let path = "a/".repeat(n * 3);
            vec![
                ("m.js".into(), format!("import x from './{path}b';\nx();\n")),
                ("m.py".into(), format!("import {}b\n", "a.".repeat(n * 3))),
                ("m.md".into(), format!("# A\n\n[x](./{path}b.md)\n")),
                ("m.c".into(), format!("#include \"{path}b.h\"\n")),
            ]
        }),
        Case::new("aliases of aliases in front matter", || {
            vec![("m.md".into(), format!("---\n{}\n---\n# A\n", aliases("")))]
        }),
        Case::new("aliases of aliases in a manifest", || {
            vec![(
                "apm.yml".into(),
                format!("name: m\nversion: 1.0.0\n{}\n", aliases("")),
            )]
        }),
        Case::new("aliases of aliases in a configuration", || {
            vec![(
                "m.yaml".into(),
                format!("apiVersion: v1\nkind: Service\n{}\n", aliases("")),
            )]
        }),
        Case::new("a DM file indented 600 levels around a string", || {
            let mut text = "/proc/f()\n".to_string();
            for depth in 1..600 {
                text.push_str(&format!("{}if(x)\n", " ".repeat(depth)));
            }
            text.push_str(&format!("{}y = \"z\"\n", " ".repeat(600)));
            vec![("m.dm".into(), text)]
        }),
        Case::new("a Python file indented 600 levels around a string", || {
            let mut text = String::new();
            for depth in 0..600 {
                text.push_str(&format!("{}if x:\n", " ".repeat(depth)));
            }
            text.push_str(&format!("{}y = \"z\"\n", " ".repeat(600)));
            vec![("m.py".into(), text)]
        }),
        Case::new("a clause whose braces close before they open", || {
            vec![(
                "m.js".into(),
                "import a from 'react';\n// import } { from 'x'\n".into(),
            )]
        }),
        Case::new("a Go import with a very long name", || {
            vec![(
                "m.go".into(),
                format!(
                    "package m\n\nimport {} \"example.com/x\"\n",
                    "a".repeat(3 << 20)
                ),
            )]
        }),
        Case::new("a dependency on the largest version number", || {
            vec![("package.json".into(), "{\"name\":\"a\",\"version\":\"1.0.0\",\"dependencies\":{\"react\":\"^18446744073709551615\",\"x\":\"1 - 18446744073709551615\"}}".into())]
        }),
        Case::new("a long run of spaces", || {
            vec![("m.txt".into(), format!("a{}b\n", " ".repeat(1_100_000)))]
        }),
        Case::new("one long word", || {
            vec![("m.txt".into(), "a".repeat(1_000_000))]
        }),
        Case::new("new expressions that name each other", || {
            vec![("m.ts".into(), "const a = new b();\nconst b = new a();\na.f();\nexport function g(x: a) { x.h(); }\n".into())]
        }),
        Case::new("a chain of route mounts", move || {
            let mut text = "const express = require('express');\nconst r0 = express.Router();\nr0.get('/x', f);\nfunction f() {}\n".to_string();
            (1..n).for_each(|i| {
                text.push_str(&format!(
                    "const r{i} = express.Router();\nr{i}.use('/a', r{});\n",
                    i - 1
                ))
            });
            vec![("routes.js".into(), text)]
        }),
        Case::new("a Verilog type with nested parameters", move || {
            vec![(
                "m.v".into(),
                format!(
                    "module m;\n  a #({}1{}) u0 (x);\nendmodule\n",
                    "b#(".repeat(n),
                    ")".repeat(n)
                ),
            )]
        }),
    ];
    for size in [250, 256, 300, 1015, 1020, 1021, 1022, 1023, 1024, 5000] {
        out.push(Case::new(
            format!("a Ruby heredoc word of {size} characters"),
            move || {
                let word = "A".repeat(size);
                vec![(
                    "m.rb".into(),
                    format!("x = <<{word}\nhi #{{1}}\n{word}\ny = 1\n"),
                )]
            },
        ));
        out.push(Case::new(
            format!("two Ruby heredocs of {size} characters in all"),
            move || {
                let word = "A".repeat(size.min(250));
                let rest = "B".repeat(size.saturating_sub(250).clamp(1, 250));
                vec![(
                    "m.rb".into(),
                    format!("f(<<{word}, <<{rest}, <<{rest}C, <<{rest}D, <<{rest}E)\nhi\n{word}\n"),
                )]
            },
        ));
        out.push(Case::new(format!("heredocs and tags of {size} characters"), move || {
            let word = "A".repeat(size);
            vec![
                ("m.sh".into(), format!("cat <<{word}\nhi $x\n{word}\n")),
                ("m.php".into(), format!("<?php\n$x = <<<{word}\nhi $x\n{word};\n")),
                ("m.tf".into(), format!("a {{\n  b = <<{word}\nhi ${{1}}\n{word}\n}}\n")),
                ("m.sql".into(), format!("CREATE FUNCTION f() RETURNS int AS ${word}$ SELECT 1 ${word}$ LANGUAGE sql;\n")),
                ("m.cpp".into(), format!("auto x = R\"{word}(a){word}\";\n")),
                ("m.html".into(), format!("<{word}><b>x</b></{word}>\n")),
                ("m.vue".into(), format!("<template><{word}><b>x</b></{word}></template>\n")),
                ("m.xml".into(), format!("<{word}><b>x</b></{word}>\n")),
                ("m.ml".into(), format!("let x = {{{}|a|{0}}}\n", word.to_lowercase())),
                ("m.lua".into(), format!("x = [{0}[a]{0}]\n", "=".repeat(size))),
                ("m.rs".into(), format!("fn f() {{ let x = r{0}\"a\"{0}; }}\n", "#".repeat(size))),
                ("m.cs".into(), format!("class A {{ string x = {0}a{0}; string y = {1}\"{2}1{3}\"; }}\n", "\"".repeat(size), "$".repeat(size), "{".repeat(size), "}".repeat(size))),
                ("m.swift".into(), format!("let x = {0}\"a\"{0}\n", "#".repeat(size))),
                ("m.jl".into(), format!("x = {0}a{0}\n", "\"".repeat(size))),
                ("m.scala".into(), format!("val x = {0}a{0}\n", "\"".repeat(size))),
                ("m.r".into(), format!("x <- r\"{0}(a){0}\"\n", "-".repeat(size))),
                ("m.f90".into(), lines_of(size, "do 10 i = 1, 3\n")),
                ("Dockerfile".into(), format!("FROM a\nRUN <<{word}\nhi\n{word}\n")),
                ("m.md".into(), format!("{0}\na\n{0}\n", "`".repeat(size))),
            ]
        }));
    }
    out
}

fn lines_of(n: usize, line: &str) -> String {
    line.repeat(n)
}

/// A few hundred bytes of YAML whose aliases stand for 9^9 values.
fn aliases(indent: &str) -> String {
    let mut text = format!("{indent}a0: &a0 [x, x, x, x, x, x, x, x, x]");
    for i in 1..9 {
        let list = vec![format!("*a{}", i - 1); 9].join(", ");
        text.push_str(&format!("\n{indent}a{i}: &a{i} [{list}]"));
    }
    text
}

/// `n` classes, each of which extends the one before and calls what the first
/// declares.
pub fn class_chains(n: usize) -> Vec<Case> {
    vec![
        Case::new(format!("a chain of {n} Python classes"), move || {
            let mut text = "class C0:\n    def f(self): pass\n".to_string();
            (1..n).for_each(|i| {
                text.push_str(&format!(
                    "class C{i}(C{}):\n    def g(self): self.f()\n",
                    i - 1
                ))
            });
            vec![("chain.py".into(), text)]
        }),
        Case::new(format!("a chain of {n} Java classes"), move || {
            let mut text = "class C0 { void f() {} }\n".to_string();
            (1..n).for_each(|i| {
                text.push_str(&format!(
                    "class C{i} extends C{} {{ void g() {{ f(); }} }}\n",
                    i - 1
                ))
            });
            vec![("Chain.java".into(), text)]
        }),
        Case::new(format!("a chain of {n} C# classes"), move || {
            let mut text = "class C0 { public void F() {} }\n".to_string();
            (1..n).for_each(|i| {
                text.push_str(&format!(
                    "class C{i} : C{} {{ void G() {{ F(); }} }}\n",
                    i - 1
                ))
            });
            vec![("Chain.cs".into(), text)]
        }),
        Case::new(
            format!("a chain of {n} C++ classes and aliases"),
            move || {
                let mut text = "struct C0 { void f(); };\nusing A0 = C0;\n".to_string();
                (1..n).for_each(|i| {
                    text.push_str(&format!(
                        "struct C{i} : C{} {{ void g() {{ f(); }} }};\nusing A{i} = A{0};\n",
                        i - 1
                    ))
                });
                vec![("chain.cpp".into(), text)]
            },
        ),
        Case::new(format!("a chain of {n} Ruby classes"), move || {
            let mut text = "class C0\n  def f; end\nend\n".to_string();
            (1..n).for_each(|i| {
                text.push_str(&format!("class C{i} < C{}\n  def g; f; end\nend\n", i - 1))
            });
            vec![("chain.rb".into(), text)]
        }),
    ]
}

/// Every sample cut at each of `parts` places: a file that ends anywhere.
pub fn cut_samples(parts: usize) -> Vec<Case> {
    let mut out = Vec::new();
    for &(file, text) in SAMPLES {
        for part in 1..parts {
            out.push(Case::one(
                file,
                &format!("its first {part} of {parts} parts"),
                move || {
                    let mut end = text.len() * part / parts;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text[..end].to_string()
                },
            ));
        }
    }
    out
}

/// A small generator of numbers (xorshift64*), so a case is named by its
/// seed and the tests need no dependency.
pub struct Numbers(u64);

impl Numbers {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Text that openers, closers, odd characters and long runs are made of.
const TOKENS: &[&str] = &[
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "<",
    ">",
    "\"",
    "'",
    "`",
    "\"\"\"",
    "'''",
    "/*",
    "*/",
    "//",
    "#",
    "--",
    "(*",
    "*)",
    "{-",
    "-}",
    "#|",
    "|#",
    "${",
    "#{",
    "$(",
    "{{",
    "}}",
    "{%",
    "%}",
    "<%",
    "%>",
    "<!--",
    "-->",
    "<<",
    "<<EOF",
    "<<~A",
    "<<<X",
    "r#\"",
    "$\"{",
    "@\"",
    "\\",
    "\\\n",
    "\r",
    "\r\n",
    "\n",
    "\n\n",
    "\t",
    " ",
    "    ",
    ":",
    "::",
    ".",
    "..",
    "...",
    ",",
    ";",
    "=",
    "=>",
    "->",
    "?.",
    "@",
    "&a",
    "*a",
    "|",
    "|-",
    "%",
    "~",
    "^",
    "$",
    "\u{0}",
    "\u{feff}",
    "é",
    "ß",
    "İ",
    "ı",
    "ŉ",
    "漢字",
    "🎉",
    "\u{301}",
    "\u{200d}",
    "\u{2028}",
    "\u{a0}",
    "\u{ff08}",
    "\u{130}\u{307}",
    "end",
    "begin",
    "if",
    "else",
    "import ",
    "from ",
    "export ",
    "class ",
    "function ",
    "def ",
    "return ",
    "0",
    "-1",
    "99999999999999999999",
    "1e999",
    "0x",
    "L1",
    "a",
    "_",
];

/// `text` changed by a few random edits: cuts, repeated and moved stretches,
/// swapped delimiters, odd characters and nested runs.
pub fn mutated(text: &str, numbers: &mut Numbers) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    let edits = 1 + numbers.below(8);
    for _ in 0..edits {
        let len = chars.len();
        let at = numbers.below(len + 1);
        let span = numbers.below(1 + (len - at).min(60));
        match numbers.below(9) {
            0 => chars.truncate(at),
            1 => {
                chars.drain(..at);
            }
            2 => {
                chars.drain(at..at + span);
            }
            3 => {
                let piece: Vec<char> = chars[at..at + span].to_vec();
                let times = 1 + numbers.below(40);
                let to = numbers.below(chars.len() + 1);
                let run: Vec<char> = std::iter::repeat_n(piece, times).flatten().collect();
                chars.splice(to..to, run);
            }
            4 => {
                const PAIRS: &[char] = &[
                    '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '`', ',', ':', '.',
                ];
                let places: Vec<usize> = chars
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| PAIRS.contains(c))
                    .map(|(i, _)| i)
                    .collect();
                if places.len() > 1 {
                    let (a, b) = (
                        places[numbers.below(places.len())],
                        places[numbers.below(places.len())],
                    );
                    chars.swap(a, b);
                }
            }
            5 => {
                let token = TOKENS[numbers.below(TOKENS.len())];
                let times = [1, 1, 1, 2, 3, 200][numbers.below(6)];
                chars.splice(at..at, token.repeat(times).chars());
            }
            6 => {
                let (a, b) = (
                    TOKENS[numbers.below(TOKENS.len())],
                    TOKENS[numbers.below(TOKENS.len())],
                );
                let times = [3, 30, 900][numbers.below(3)];
                chars.splice(at..at, format!("{a}{b}").repeat(times).chars());
            }
            7 if len > 0 => {
                let token = TOKENS[numbers.below(TOKENS.len())];
                let i = numbers.below(len);
                chars.splice(i..i + 1, token.chars());
            }
            _ => {
                // Two pieces of another sample.
                let other: Vec<char> = SAMPLES[numbers.below(SAMPLES.len())].1.chars().collect();
                let from = numbers.below(other.len());
                let to = from + numbers.below(other.len() - from + 1);
                chars.splice(at..at, other[from..to].iter().copied());
            }
        }
        if chars.len() > 200_000 {
            chars.truncate(200_000);
        }
    }
    chars.into_iter().collect()
}

/// `count` random cases from `seed` on: a sample, or a stretch of one of
/// `corpus` (files of the repository), after [`mutated`].
pub fn random(seed: u64, count: u64, corpus: Vec<(String, String)>) -> Vec<Case> {
    let corpus = std::sync::Arc::new(corpus);
    (seed..seed + count)
        .map(|seed| {
            let corpus = corpus.clone();
            Case::new(format!("random file {seed}"), move || {
                let mut numbers = Numbers::new(seed);
                let (file, text) = if !corpus.is_empty() && numbers.below(2) == 0 {
                    let (file, text) = &corpus[numbers.below(corpus.len())];
                    let lines: Vec<&str> = text.split_inclusive('\n').collect();
                    let from = numbers.below(lines.len());
                    let to = from + 1 + numbers.below((lines.len() - from).min(120));
                    (file.clone(), lines[from..to.min(lines.len())].concat())
                } else {
                    let (file, text) = SAMPLES[numbers.below(SAMPLES.len())];
                    (file.to_string(), text.to_string())
                };
                vec![(file, mutated(&text, &mut numbers))]
            })
        })
        .collect()
}

/// The stack of the threads a program that links the libraries calls them
/// from: Rust's default for a spawned thread, and so tokio's.
pub const SMALL_STACK: usize = 2 << 20;

const SHARE: &str = "GRAPHICLE_DEEP_FILES_SHARE";

/// In a child process of [`survivors`], run its share of `cases`, each on a
/// thread with [`SMALL_STACK`]; in any other process, nothing.
pub fn child(cases: &[Case], run: impl Fn(&Case) + Copy + Send + Sync) {
    let Ok(share) = std::env::var(SHARE) else {
        return;
    };
    let (first, step) = share.split_once('/').unwrap();
    let (first, step): (usize, usize) = (first.parse().unwrap(), step.parse().unwrap());
    let say = |line: String| {
        let mut out = std::io::stdout().lock();
        out.write_all(line.as_bytes())
            .and_then(|()| out.flush())
            .unwrap();
    };
    for index in (first..cases.len()).step_by(step) {
        let case = &cases[index];
        if !chosen(case) {
            continue;
        }
        say(format!("\n@start {index}\n"));
        let started = std::time::Instant::now();
        let done = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(SMALL_STACK)
                .spawn_scoped(scope, || run(case))
                .unwrap()
                .join()
        });
        if let Err(panic) = done {
            let text = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()))
                .unwrap_or_default();
            say(format!("\n@panic {index} {}\n", text.replace('\n', " ")));
        }
        let took = started.elapsed().as_secs_f64();
        if took > 5.0 {
            say(format!("\n@slow {index} {took:.1}\n"));
        }
    }
    say("\n@all\n".into());
}

/// `GRAPHICLE_DEEP_FILES_ONLY=<text>` runs only the cases with that text in
/// their name, to look at one of them by hand.
fn chosen(case: &Case) -> bool {
    std::env::var("GRAPHICLE_DEEP_FILES_ONLY").map_or(true, |text| case.name.contains(&text))
}

/// Run `cases` in child processes of this test program that run only the
/// test `test` (which calls [`child`]), and list the cases that did not come
/// back: the process ended, the case panicked, or it took longer than
/// `limit`.
pub fn survivors(test: &str, cases: &[Case], limit: Duration) -> Vec<String> {
    let workers = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(1, 6);
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let failures = &failures;
            scope.spawn(move || {
                let mut first = worker;
                while first < cases.len() {
                    match share(test, cases, first, workers, limit) {
                        Ok(panics) => {
                            note(failures, cases, panics);
                            return;
                        }
                        Err((panics, index, how)) => {
                            note(failures, cases, panics);
                            note(failures, cases, vec![(index, how)]);
                            first = index + workers;
                        }
                    }
                }
            });
        }
    });
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    failures.into_iter().map(|(_, text)| text).collect()
}

fn note(
    failures: &std::sync::Mutex<Vec<(usize, String)>>,
    cases: &[Case],
    found: Vec<(usize, String)>,
) {
    for (index, how) in found {
        let text = format!("{}: {how}", cases[index].name);
        eprintln!("  {text}");
        failures.lock().unwrap().push((index, text));
    }
}

type Share = Result<Vec<(usize, String)>, (Vec<(usize, String)>, usize, String)>;

fn share(test: &str, cases: &[Case], first: usize, step: usize, limit: Duration) -> Share {
    let program = std::env::current_exe().unwrap();
    // A case that asks for all the memory there is must be refused it here,
    // not end the machine's other work.
    let mut command = if cfg!(target_os = "linux") {
        let mut shell = Command::new("sh");
        shell
            .args(["-c", "ulimit -v 4000000; exec \"$0\" \"$@\""])
            .arg(&program);
        shell
    } else {
        Command::new(&program)
    };
    let mut child = command
        .args([
            test,
            "--exact",
            "--nocapture",
            "--include-ignored",
            "--test-threads=1",
        ])
        .env(SHARE, format!("{first}/{step}"))
        .env("GRAPHICLE_MAX_WORKERS", "2")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(output)
            .split(b'\n')
            .map_while(Result::ok)
        {
            if sender
                .send(String::from_utf8_lossy(&line).into_owned())
                .is_err()
            {
                return;
            }
        }
    });
    let mut current = first;
    let mut panics = Vec::new();
    loop {
        match lines.recv_timeout(limit) {
            Ok(line) => {
                if let Some(index) = line.strip_prefix("@start ") {
                    current = index.trim().parse().unwrap();
                } else if let Some(rest) = line.strip_prefix("@panic ") {
                    let text = rest.split_once(' ').map_or("", |(_, text)| text);
                    panics.push((current, format!("panicked: {text}")));
                } else if let Some(rest) = line.strip_prefix("@slow ") {
                    let seconds = rest.split_once(' ').map_or("", |(_, seconds)| seconds);
                    eprintln!("  slow: {}: {seconds} s", cases[current].name);
                } else if line.trim() == "@all" {
                    let _ = child.wait();
                    return Ok(panics);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err((
                    panics,
                    current,
                    format!("no end within {} s", limit.as_secs()),
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let status = child.wait().unwrap();
                return Err((panics, current, format!("ended the process ({status})")));
            }
        }
    }
}

/// The text files of the repository below `root` with a name the libraries
/// read, at most `most` of them, spread over the whole list.
pub fn corpus(root: &std::path::Path, most: usize) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if path.is_dir() {
                if !name.starts_with('.')
                    && !["target", "node_modules", "vendor"].contains(&name.as_str())
                {
                    folders.push(path);
                }
            } else if path.is_file() && name.contains('.') && !name.ends_with(".lock") {
                files.push(path);
            }
        }
    }
    files.sort();
    let step = files.len().div_ceil(most.max(1)).max(1);
    files
        .iter()
        .step_by(step)
        .filter_map(|path| {
            let text = std::fs::read_to_string(path).ok()?;
            let name = path.file_name()?.to_string_lossy().into_owned();
            (!text.is_empty() && text.len() < 400_000).then_some((name, text))
        })
        .collect()
}
