//! Upstream graphify 0.9.126 `extractors/pascal.py` (the regex path, which a plain
//! `pip install graphifyy` runs: `tree-sitter-pascal` is an optional extra) and
//! `extractors/pascal_forms.py`, with `pascal_class_resolution.py`, `pascal_resolution.py`,
//! `dfm_resolution.py` and the unit and class lookups of `resolution.py` (D-193). Each case is
//! a set of files and the nodes and edges upstream makes of them (`graphify update .` of 0.9.126
//! on the same files), as `label@source_file`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::Extraction;

/// The files extracted and resolved as one corpus.
fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &files, 1)
}

/// The nodes (`N label@file`) of the Pascal and form files and the sourceless ones, and the edges
/// (`E relation source@file -> target@file`) of the Pascal and form files.
fn shape(ext: &Extraction) -> BTreeSet<String> {
    let pas = |f: &str| {
        [".pas", ".pp", ".dpr", ".lpr", ".inc", ".dfm", ".lfm"]
            .iter()
            .any(|e| f.ends_with(e))
    };
    let at: BTreeMap<&str, String> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), format!("{}@{}", n.label, n.source_file)))
        .collect();
    let mut out = BTreeSet::new();
    for n in &ext.nodes {
        if pas(&n.source_file) || n.source_file.is_empty() {
            out.insert(format!("N {}@{}", n.label, n.source_file));
        }
    }
    for e in &ext.edges {
        if pas(e.source_file.as_str()) {
            out.insert(format!(
                "E {} {} -> {}",
                e.relation,
                at[e.source.as_str()],
                at[e.target.as_str()]
            ));
        }
    }
    out
}

/// The upstream fixtures of the Pascal and form files (`tests/fixtures`), as the 0.9.126 graph of the `upstream` CI corpus holds them.
#[test]
fn test_upstream_fixtures() {
    let ext = run(&[
        (
            "tests/fixtures/sample.dfm",
            r#"object MainForm: TMainForm
  Left = 100
  Top = 100
  Width = 640
  Height = 480
  Caption = 'Sample Form'
  OnCreate = FormCreate
  OnDestroy = FormDestroy
  object Panel1: TPanel
    Align = alTop
    Height = 40
    object ButtonOK: TButton
      Caption = 'OK'
      OnClick = ButtonOKClick
    end
    object ButtonCancel: TButton
      Caption = 'Cancel'
      OnClick = ButtonCancelClick
    end
  end
  object Memo1: TMemo
    Align = alClient
    OnChange = Memo1Change
  end
  object StatusBar1: TStatusBar
    Align = alBottom
  end
end
"#,
        ),
        (
            "tests/fixtures/sample.lfm",
            r#"object SampleForm: TSampleForm
  Left = 100
  Top = 100
  Caption = 'Sample Form'
  ClientHeight = 300
  ClientWidth = 400
  object PanelMain: TPanel
    Left = 0
    Top = 0
    Width = 400
    Height = 260
    object ButtonOK: TButton
      Left = 160
      Top = 220
      Width = 75
      Height = 25
      Caption = 'OK'
      OnClick = ButtonOKClick
    end
    object LabelTitle: TLabel
      Left = 10
      Top = 10
      Caption = 'Title'
    end
  end
  object TimerRefresh: TTimer
    Interval = 1000
    OnTimer = TimerRefreshTimer
  end
end
"#,
        ),
        (
            "tests/fixtures/sample.pas",
            r#"unit SampleUnit;

interface

uses
  SysUtils, Classes;

type
  IProcessor = interface
    procedure Process;
    function GetCount: Integer;
  end;

  TBaseProcessor = class(TObject)
  public
    procedure Initialize; virtual;
    function GetCount: Integer; virtual;
  end;

  TDataProcessor = class(TBaseProcessor, IProcessor)
  private
    FCount: Integer;
  public
    constructor Create;
    procedure Initialize; override;
    procedure Process;
    function GetCount: Integer; override;
    procedure Reset;
  end;

implementation

procedure TBaseProcessor.Initialize;
begin
  { base init }
end;

function TBaseProcessor.GetCount: Integer;
begin
  Result := 0;
end;

constructor TDataProcessor.Create;
begin
  inherited;
  FCount := 0;
end;

procedure TDataProcessor.Initialize;
begin
  inherited Initialize;
  FCount := 0;
end;

procedure TDataProcessor.Process;
begin
  Inc(FCount);
  Reset;
end;

function TDataProcessor.GetCount: Integer;
begin
  Result := FCount;
end;

procedure TDataProcessor.Reset;
begin
  FCount := 0;
end;

end.
"#,
        ),
        (
            "tests/fixtures/sample_inherited.dfm",
            r#"object ChildForm: TChildForm
  Caption = 'Child'
  inherited InheritedPanel: TPanel
    Left = 0
    OnClick = InheritedPanelClick
  end
  inline FrameHost: TFrameWidget
    Top = 10
  end
  object NativePanel: TPanel
    Top = 20
  end
end
"#,
        ),
        (
            "tests/fixtures/sample_inherited.lfm",
            r#"object ChildForm: TChildForm
  Caption = 'Child'
  inherited InheritedPanel: TPanel
    Left = 0
    OnClick = InheritedPanelClick
  end
  inline FrameHost: TFrameWidget
    Top = 10
  end
  object NativePanel: TPanel
    Top = 20
  end
end
"#,
        ),
        (
            "tests/fixtures/sample_record_methods.pas",
            r#"unit RecordMethodsUnit;

interface

type
  TVec = record
    X, Y: Integer;
    function Len: Integer;
    class operator Add(a, b: TVec): TVec;
  end;

implementation

function TVec.Len: Integer;
begin
  Result := 0;
end;

class operator TVec.Add(a, b: TVec): TVec;
begin
  Result.X := a.X + b.X;
  Result.Y := a.Y + b.Y;
end;

end.
"#,
        ),
        (
            "tests/fixtures/sample_scoped_calls.pas",
            r#"unit ScopedCallsUnit;

interface

type
  TFirstWidget = class(TObject)
  public
    procedure Configure;
    procedure Reset;
  end;

  TSecondWidget = class(TObject)
  public
    procedure Configure;
    procedure Reset;
  end;

  TBaseWidget = class(TObject)
  public
    procedure Prepare;
  end;

  TDerivedWidget = class(TBaseWidget)
  public
    procedure Run;
  end;

implementation

procedure TFirstWidget.Configure;
begin
  Reset;
end;

procedure TFirstWidget.Reset;
begin
  { first reset }
end;

procedure TSecondWidget.Configure;
begin
  Reset;
end;

procedure TSecondWidget.Reset;
begin
  { second reset }
end;

procedure TBaseWidget.Prepare;
begin
  { base prepare }
end;

procedure TDerivedWidget.Run;
begin
  Prepare;
end;

end.
"#,
        ),
        (
            "tests/fixtures/pascal_cross_file/BaseGadget.pas",
            r#"unit BaseGadget;

interface

type
  TBaseGadget = class(TObject)
  public
    procedure Prepare;
  end;

implementation

procedure TBaseGadget.Prepare;
begin
  { base prepare }
end;

end.
"#,
        ),
        (
            "tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            r#"unit DerivedGadget;

interface

uses
  BaseGadget;

type
  TDerivedGadget = class(TBaseGadget)
  public
    procedure Run;
  end;

implementation

procedure TDerivedGadget.Run;
begin
  Prepare;
end;

end.
"#,
        ),
        (
            "tests/fixtures/pascal_cross_file/OtherGadget.pas",
            r#"unit OtherGadget;

interface

type
  TOtherGadget = class(TObject)
  public
    procedure Prepare;
  end;

implementation

procedure TOtherGadget.Prepare;
begin
  { unrelated prepare }
end;

end.
"#,
        ),
    ]);
    assert_eq!(
        shape(&ext),
        [
            "E calls Configure()@tests/fixtures/sample_scoped_calls.pas -> Reset()@tests/fixtures/sample_scoped_calls.pas",
            "E calls Configure()@tests/fixtures/sample_scoped_calls.pas -> Reset()@tests/fixtures/sample_scoped_calls.pas",
            "E calls Process()@tests/fixtures/sample.pas -> Reset()@tests/fixtures/sample.pas",
            "E calls Run()@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> Prepare()@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E calls Run()@tests/fixtures/sample_scoped_calls.pas -> Prepare()@tests/fixtures/sample_scoped_calls.pas",
            "E contains BaseGadget.pas@tests/fixtures/pascal_cross_file/BaseGadget.pas -> BaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E contains BaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas -> TBaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E contains DerivedGadget.pas@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> DerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "E contains DerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> TDerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "E contains OtherGadget.pas@tests/fixtures/pascal_cross_file/OtherGadget.pas -> OtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "E contains OtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas -> TOtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "E contains RecordMethodsUnit@tests/fixtures/sample_record_methods.pas -> TVec@tests/fixtures/sample_record_methods.pas",
            "E contains SampleUnit@tests/fixtures/sample.pas -> IProcessor@tests/fixtures/sample.pas",
            "E contains SampleUnit@tests/fixtures/sample.pas -> TBaseProcessor@tests/fixtures/sample.pas",
            "E contains SampleUnit@tests/fixtures/sample.pas -> TDataProcessor@tests/fixtures/sample.pas",
            "E contains ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas -> TBaseWidget@tests/fixtures/sample_scoped_calls.pas",
            "E contains ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas -> TDerivedWidget@tests/fixtures/sample_scoped_calls.pas",
            "E contains ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas -> TFirstWidget@tests/fixtures/sample_scoped_calls.pas",
            "E contains ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas -> TSecondWidget@tests/fixtures/sample_scoped_calls.pas",
            "E contains TChildForm@tests/fixtures/sample_inherited.dfm -> TFrameWidget@tests/fixtures/sample_inherited.dfm",
            "E contains TChildForm@tests/fixtures/sample_inherited.dfm -> TPanel@tests/fixtures/sample_inherited.dfm",
            "E contains TChildForm@tests/fixtures/sample_inherited.lfm -> TFrameWidget@tests/fixtures/sample_inherited.lfm",
            "E contains TChildForm@tests/fixtures/sample_inherited.lfm -> TPanel@tests/fixtures/sample_inherited.lfm",
            "E contains TMainForm@tests/fixtures/sample.dfm -> TMemo@tests/fixtures/sample.dfm",
            "E contains TMainForm@tests/fixtures/sample.dfm -> TPanel@tests/fixtures/sample.dfm",
            "E contains TMainForm@tests/fixtures/sample.dfm -> TStatusBar@tests/fixtures/sample.dfm",
            "E contains TPanel@tests/fixtures/sample.dfm -> TButton@tests/fixtures/sample.dfm",
            "E contains TPanel@tests/fixtures/sample.lfm -> TButton@tests/fixtures/sample.lfm",
            "E contains TPanel@tests/fixtures/sample.lfm -> TLabel@tests/fixtures/sample.lfm",
            "E contains TSampleForm@tests/fixtures/sample.lfm -> TPanel@tests/fixtures/sample.lfm",
            "E contains TSampleForm@tests/fixtures/sample.lfm -> TTimer@tests/fixtures/sample.lfm",
            "E contains sample.dfm@tests/fixtures/sample.dfm -> TMainForm@tests/fixtures/sample.dfm",
            "E contains sample.lfm@tests/fixtures/sample.lfm -> TSampleForm@tests/fixtures/sample.lfm",
            "E contains sample.pas@tests/fixtures/sample.pas -> SampleUnit@tests/fixtures/sample.pas",
            "E contains sample_inherited.dfm@tests/fixtures/sample_inherited.dfm -> TChildForm@tests/fixtures/sample_inherited.dfm",
            "E contains sample_inherited.lfm@tests/fixtures/sample_inherited.lfm -> TChildForm@tests/fixtures/sample_inherited.lfm",
            "E contains sample_record_methods.pas@tests/fixtures/sample_record_methods.pas -> RecordMethodsUnit@tests/fixtures/sample_record_methods.pas",
            "E contains sample_scoped_calls.pas@tests/fixtures/sample_scoped_calls.pas -> ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas",
            "E imports DerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> BaseGadget.pas@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E imports SampleUnit@tests/fixtures/sample.pas -> classes@",
            "E imports SampleUnit@tests/fixtures/sample.pas -> sysutils@",
            "E inherits TBaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas -> TObject@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E inherits TBaseProcessor@tests/fixtures/sample.pas -> TObject@tests/fixtures/sample.pas",
            "E inherits TBaseWidget@tests/fixtures/sample_scoped_calls.pas -> TObject@tests/fixtures/sample_scoped_calls.pas",
            "E inherits TDataProcessor@tests/fixtures/sample.pas -> IProcessor@tests/fixtures/sample.pas",
            "E inherits TDataProcessor@tests/fixtures/sample.pas -> TBaseProcessor@tests/fixtures/sample.pas",
            "E inherits TDerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> TBaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E inherits TDerivedWidget@tests/fixtures/sample_scoped_calls.pas -> TBaseWidget@tests/fixtures/sample_scoped_calls.pas",
            "E inherits TFirstWidget@tests/fixtures/sample_scoped_calls.pas -> TObject@tests/fixtures/sample_scoped_calls.pas",
            "E inherits TOtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas -> TObject@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "E inherits TSecondWidget@tests/fixtures/sample_scoped_calls.pas -> TObject@tests/fixtures/sample_scoped_calls.pas",
            "E method IProcessor@tests/fixtures/sample.pas -> GetCount()@tests/fixtures/sample.pas",
            "E method IProcessor@tests/fixtures/sample.pas -> Process()@tests/fixtures/sample.pas",
            "E method TBaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas -> Prepare()@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "E method TBaseProcessor@tests/fixtures/sample.pas -> GetCount()@tests/fixtures/sample.pas",
            "E method TBaseProcessor@tests/fixtures/sample.pas -> Initialize()@tests/fixtures/sample.pas",
            "E method TBaseWidget@tests/fixtures/sample_scoped_calls.pas -> Prepare()@tests/fixtures/sample_scoped_calls.pas",
            "E method TDataProcessor@tests/fixtures/sample.pas -> Create()@tests/fixtures/sample.pas",
            "E method TDataProcessor@tests/fixtures/sample.pas -> GetCount()@tests/fixtures/sample.pas",
            "E method TDataProcessor@tests/fixtures/sample.pas -> Initialize()@tests/fixtures/sample.pas",
            "E method TDataProcessor@tests/fixtures/sample.pas -> Process()@tests/fixtures/sample.pas",
            "E method TDataProcessor@tests/fixtures/sample.pas -> Reset()@tests/fixtures/sample.pas",
            "E method TDerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas -> Run()@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "E method TDerivedWidget@tests/fixtures/sample_scoped_calls.pas -> Run()@tests/fixtures/sample_scoped_calls.pas",
            "E method TFirstWidget@tests/fixtures/sample_scoped_calls.pas -> Configure()@tests/fixtures/sample_scoped_calls.pas",
            "E method TFirstWidget@tests/fixtures/sample_scoped_calls.pas -> Reset()@tests/fixtures/sample_scoped_calls.pas",
            "E method TOtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas -> Prepare()@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "E method TSecondWidget@tests/fixtures/sample_scoped_calls.pas -> Configure()@tests/fixtures/sample_scoped_calls.pas",
            "E method TSecondWidget@tests/fixtures/sample_scoped_calls.pas -> Reset()@tests/fixtures/sample_scoped_calls.pas",
            "E method TVec@tests/fixtures/sample_record_methods.pas -> Add()@tests/fixtures/sample_record_methods.pas",
            "E method TVec@tests/fixtures/sample_record_methods.pas -> Len()@tests/fixtures/sample_record_methods.pas",
            "E references TButton@tests/fixtures/sample.dfm -> ButtonCancelClick()@tests/fixtures/sample.dfm",
            "E references TButton@tests/fixtures/sample.dfm -> ButtonOKClick()@tests/fixtures/sample.dfm",
            "E references TButton@tests/fixtures/sample.lfm -> ButtonOKClick()@tests/fixtures/sample.lfm",
            "E references TMainForm@tests/fixtures/sample.dfm -> FormCreate()@tests/fixtures/sample.dfm",
            "E references TMainForm@tests/fixtures/sample.dfm -> FormDestroy()@tests/fixtures/sample.dfm",
            "E references TMemo@tests/fixtures/sample.dfm -> Memo1Change()@tests/fixtures/sample.dfm",
            "E references TPanel@tests/fixtures/sample_inherited.dfm -> InheritedPanelClick()@tests/fixtures/sample_inherited.dfm",
            "E references TPanel@tests/fixtures/sample_inherited.lfm -> InheritedPanelClick()@tests/fixtures/sample_inherited.lfm",
            "E references TTimer@tests/fixtures/sample.lfm -> TimerRefreshTimer()@tests/fixtures/sample.lfm",
            "N classes@",
            "N sysutils@",
            "N Add()@tests/fixtures/sample_record_methods.pas",
            "N BaseGadget.pas@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "N BaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "N ButtonCancelClick()@tests/fixtures/sample.dfm",
            "N ButtonOKClick()@tests/fixtures/sample.dfm",
            "N ButtonOKClick()@tests/fixtures/sample.lfm",
            "N Configure()@tests/fixtures/sample_scoped_calls.pas",
            "N Configure()@tests/fixtures/sample_scoped_calls.pas",
            "N Create()@tests/fixtures/sample.pas",
            "N DerivedGadget.pas@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "N DerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "N FormCreate()@tests/fixtures/sample.dfm",
            "N FormDestroy()@tests/fixtures/sample.dfm",
            "N GetCount()@tests/fixtures/sample.pas",
            "N GetCount()@tests/fixtures/sample.pas",
            "N GetCount()@tests/fixtures/sample.pas",
            "N IProcessor@tests/fixtures/sample.pas",
            "N InheritedPanelClick()@tests/fixtures/sample_inherited.dfm",
            "N InheritedPanelClick()@tests/fixtures/sample_inherited.lfm",
            "N Initialize()@tests/fixtures/sample.pas",
            "N Initialize()@tests/fixtures/sample.pas",
            "N Len()@tests/fixtures/sample_record_methods.pas",
            "N Memo1Change()@tests/fixtures/sample.dfm",
            "N OtherGadget.pas@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "N OtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "N Prepare()@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "N Prepare()@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "N Prepare()@tests/fixtures/sample_scoped_calls.pas",
            "N Process()@tests/fixtures/sample.pas",
            "N Process()@tests/fixtures/sample.pas",
            "N RecordMethodsUnit@tests/fixtures/sample_record_methods.pas",
            "N Reset()@tests/fixtures/sample.pas",
            "N Reset()@tests/fixtures/sample_scoped_calls.pas",
            "N Reset()@tests/fixtures/sample_scoped_calls.pas",
            "N Run()@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "N Run()@tests/fixtures/sample_scoped_calls.pas",
            "N SampleUnit@tests/fixtures/sample.pas",
            "N ScopedCallsUnit@tests/fixtures/sample_scoped_calls.pas",
            "N TBaseGadget@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "N TBaseProcessor@tests/fixtures/sample.pas",
            "N TBaseWidget@tests/fixtures/sample_scoped_calls.pas",
            "N TButton@tests/fixtures/sample.dfm",
            "N TButton@tests/fixtures/sample.lfm",
            "N TChildForm@tests/fixtures/sample_inherited.dfm",
            "N TChildForm@tests/fixtures/sample_inherited.lfm",
            "N TDataProcessor@tests/fixtures/sample.pas",
            "N TDerivedGadget@tests/fixtures/pascal_cross_file/DerivedGadget.pas",
            "N TDerivedWidget@tests/fixtures/sample_scoped_calls.pas",
            "N TFirstWidget@tests/fixtures/sample_scoped_calls.pas",
            "N TFrameWidget@tests/fixtures/sample_inherited.dfm",
            "N TFrameWidget@tests/fixtures/sample_inherited.lfm",
            "N TLabel@tests/fixtures/sample.lfm",
            "N TMainForm@tests/fixtures/sample.dfm",
            "N TMemo@tests/fixtures/sample.dfm",
            "N TObject@tests/fixtures/pascal_cross_file/BaseGadget.pas",
            "N TObject@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "N TObject@tests/fixtures/sample.pas",
            "N TObject@tests/fixtures/sample_scoped_calls.pas",
            "N TOtherGadget@tests/fixtures/pascal_cross_file/OtherGadget.pas",
            "N TPanel@tests/fixtures/sample.dfm",
            "N TPanel@tests/fixtures/sample.lfm",
            "N TPanel@tests/fixtures/sample_inherited.dfm",
            "N TPanel@tests/fixtures/sample_inherited.lfm",
            "N TSampleForm@tests/fixtures/sample.lfm",
            "N TSecondWidget@tests/fixtures/sample_scoped_calls.pas",
            "N TStatusBar@tests/fixtures/sample.dfm",
            "N TTimer@tests/fixtures/sample.lfm",
            "N TVec@tests/fixtures/sample_record_methods.pas",
            "N TimerRefreshTimer()@tests/fixtures/sample.lfm",
            "N sample.dfm@tests/fixtures/sample.dfm",
            "N sample.lfm@tests/fixtures/sample.lfm",
            "N sample.pas@tests/fixtures/sample.pas",
            "N sample_inherited.dfm@tests/fixtures/sample_inherited.dfm",
            "N sample_inherited.lfm@tests/fixtures/sample_inherited.lfm",
            "N sample_record_methods.pas@tests/fixtures/sample_record_methods.pas",
            "N sample_scoped_calls.pas@tests/fixtures/sample_scoped_calls.pas",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<BTreeSet<_>>()
    );
}

/// Base classes in units that no name convention finds, a `uses` list with `in`, a form beside its unit (their stems share an id upstream, so an edge to either from another file is lost), and a form's handlers bound to the unit's methods.
#[test]
fn test_forms_scope_stems_and_stubs() {
    let ext = run(&[
        (
            "Base1.pas",
            r#"unit Base1;
interface
type
  TFoo = class
    procedure Alpha;
  end;
implementation
procedure TFoo.Alpha; begin end;
end.
"#,
        ),
        (
            "Base2.pas",
            r#"unit Base2;
interface
type
  TFoo = class
    procedure Alpha;
    procedure Beta;
  end;
implementation
procedure TFoo.Alpha; begin end;
procedure TFoo.Beta; begin end;
end.
"#,
        ),
        (
            "Der.pas",
            r#"unit Der;
interface
uses Base2, Missing.Unit, Der2 in 'sub\Der2.pas';
type
  TBar = class(TFoo)
    procedure Run;
  end;
  TBaz = class(TQux)
    procedure Run2;
  end;
implementation
uses Base2, Base1;
procedure TBar.Run; begin Alpha; Beta; end;
procedure TBaz.Run2; begin Alpha; end;
end.
"#,
        ),
        (
            "Form1.pas",
            r#"unit Form1;
interface
type
  TForm1 = class(TObject)
    procedure Btn1Click(Sender: TObject);
    procedure Btn1Click2(Sender: TObject);
  end;
implementation
procedure TForm1.Btn1Click(Sender: TObject); begin end;
procedure TForm1.Btn1Click2(Sender: TObject); begin end;
end.
"#,
        ),
        (
            "Form1.dfm",
            r#"object Form1: TForm1
  object B: TButton
    OnClick = Btn1Click
    OnEnter = btn1click
    OnExit = Gone
  end
end
"#,
        ),
        (
            "sub/Form2.pas",
            r#"unit Form2;
interface
uses Form1;
type
  TForm2 = class(TForm1)
  end;
implementation
end.
"#,
        ),
        (
            "sub/Der2.pas",
            r#"unit Der2; interface implementation end.
"#,
        ),
    ]);
    assert_eq!(
        shape(&ext),
        [
            "E contains Base1.pas@Base1.pas -> Base1@Base1.pas",
            "E contains Base1@Base1.pas -> TFoo@Base1.pas",
            "E contains Base2.pas@Base2.pas -> Base2@Base2.pas",
            "E contains Base2@Base2.pas -> TFoo@Base2.pas",
            "E contains Der.pas@Der.pas -> Der@Der.pas",
            "E contains Der2.pas@sub/Der2.pas -> Der2@sub/Der2.pas",
            "E contains Der@Der.pas -> TBar@Der.pas",
            "E contains Der@Der.pas -> TBaz@Der.pas",
            "E contains Form1.dfm@Form1.dfm -> TForm1@Form1.dfm",
            "E contains Form1.pas@Form1.pas -> Form1@Form1.pas",
            "E contains Form1@Form1.pas -> TForm1@Form1.pas",
            "E contains Form2.pas@sub/Form2.pas -> Form2@sub/Form2.pas",
            "E contains Form2@sub/Form2.pas -> TForm2@sub/Form2.pas",
            "E contains TForm1@Form1.dfm -> TButton@Form1.dfm",
            "E imports Der@Der.pas -> Base1.pas@Base1.pas",
            "E imports Der@Der.pas -> Base2.pas@Base2.pas",
            "E imports Der@Der.pas -> Der2.pas@sub/Der2.pas",
            "E imports Der@Der.pas -> missing_unit@",
            "E imports Form2@sub/Form2.pas -> form1@",
            "E inherits TBar@Der.pas -> TFoo@Der.pas",
            "E inherits TBaz@Der.pas -> TQux@Der.pas",
            "E inherits TForm1@Form1.pas -> TObject@Form1.pas",
            "E method TBar@Der.pas -> Run()@Der.pas",
            "E method TBaz@Der.pas -> Run2()@Der.pas",
            "E method TFoo@Base1.pas -> Alpha()@Base1.pas",
            "E method TFoo@Base2.pas -> Alpha()@Base2.pas",
            "E method TFoo@Base2.pas -> Beta()@Base2.pas",
            "E method TForm1@Form1.pas -> Btn1Click()@Form1.pas",
            "E method TForm1@Form1.pas -> Btn1Click2()@Form1.pas",
            "E references Btn1Click()@Form1.dfm -> Btn1Click()@Form1.pas",
            "E references TButton@Form1.dfm -> Btn1Click()@Form1.dfm",
            "E references TButton@Form1.dfm -> Gone()@Form1.dfm",
            "E references TForm1@Form1.dfm -> TForm1@Form1.pas",
            "N Alpha()@Base1.pas",
            "N Alpha()@Base2.pas",
            "N Base1.pas@Base1.pas",
            "N Base1@Base1.pas",
            "N Base2.pas@Base2.pas",
            "N Base2@Base2.pas",
            "N Beta()@Base2.pas",
            "N Btn1Click()@Form1.dfm",
            "N Btn1Click()@Form1.pas",
            "N Btn1Click2()@Form1.pas",
            "N Der.pas@Der.pas",
            "N Der2.pas@sub/Der2.pas",
            "N Der2@sub/Der2.pas",
            "N Der@Der.pas",
            "N Form1.dfm@Form1.dfm",
            "N Form1.pas@Form1.pas",
            "N Form1@Form1.pas",
            "N Form2.pas@sub/Form2.pas",
            "N Form2@sub/Form2.pas",
            "N Gone()@Form1.dfm",
            "N Run()@Der.pas",
            "N Run2()@Der.pas",
            "N TBar@Der.pas",
            "N TBaz@Der.pas",
            "N TButton@Form1.dfm",
            "N TFoo@Base1.pas",
            "N TFoo@Base2.pas",
            "N TFoo@Der.pas",
            "N TForm1@Form1.dfm",
            "N TForm1@Form1.pas",
            "N TForm2@sub/Form2.pas",
            "N TObject@Form1.pas",
            "N TQux@Der.pas",
            "N form1@",
            "N missing_unit@",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<BTreeSet<_>>()
    );
}

/// Units in other directories bind by their bare name when only one file has it; a call to a method of a base class in another file; `.lpr`, `.pp` and `.inc`.
#[test]
fn test_project_root_alias_and_inherited_calls() {
    let ext = run(&[
        (
            "lib/Common.pas",
            r#"unit Common;
interface
type
  TBaseX = class(TObject)
    procedure DoThing; virtual;
    procedure Shared;
  end;
  TMid = class(TBaseX)
    procedure MidOp;
  end;
implementation
procedure TBaseX.DoThing; begin end;
procedure TBaseX.Shared; begin end;
procedure TMid.MidOp; begin Shared; end;
end.
"#,
        ),
        (
            "other/Common2.pas",
            r#"unit Common2;
interface
type
  TBaseX = class(TObject)
    procedure DoThing; virtual;
  end;
implementation
procedure TBaseX.DoThing; begin end;
end.
"#,
        ),
        (
            "app/Derived.pas",
            r#"unit Derived;
interface
uses Common, Classes;
type
  TDerived = class(TMid)
    procedure Go;
    procedure Go2;
  end;
  TD2 = class(TList<Integer>)
  end;
  TD3 = class(TBaseX)
    procedure Go3; override;
  end;
  TRef = class of TDerived;
implementation
procedure TDerived.Go; begin DoThing; MidOp; Shared; Helper2(1); end;
procedure TDerived.Go2; begin Go; Self.Go; Obj.Go; inherited Go2; end;
procedure TD3.Go3; begin DoThing end;
function Helper2(x: Integer): Integer; begin Result := x end;
end.
"#,
        ),
        (
            "app/App.lpr",
            r#"program App;
uses Derived, Common;
begin
  Go;
end.
"#,
        ),
        (
            "app/inc1.inc",
            r#"unit Inc1;
interface
type TInc = class end;
implementation
end.
"#,
        ),
        (
            "app/Pp1.pp",
            r#"unit pp1;
{$mode objfpc}
interface
uses sysutils, Derived;
type TPp = class(TDerived) procedure Q; end;
implementation
procedure TPp.Q; begin Go end;
end.
"#,
        ),
        (
            "app/Derived.dfm",
            r#"object Derived: TDerived
  OnClick = Go
  OnShow = Go3
end
"#,
        ),
    ]);
    assert_eq!(
        shape(&ext),
        [
            "E calls Go()@app/Derived.pas -> DoThing()@lib/Common.pas",
            "E calls Go()@app/Derived.pas -> Helper2()@app/Derived.pas",
            "E calls Go()@app/Derived.pas -> MidOp()@lib/Common.pas",
            "E calls Go()@app/Derived.pas -> Shared()@lib/Common.pas",
            "E calls Go2()@app/Derived.pas -> Go()@app/Derived.pas",
            "E calls MidOp()@lib/Common.pas -> Shared()@lib/Common.pas",
            "E contains App.lpr@app/App.lpr -> App@app/App.lpr",
            "E contains Common.pas@lib/Common.pas -> Common@lib/Common.pas",
            "E contains Common2.pas@other/Common2.pas -> Common2@other/Common2.pas",
            "E contains Common2@other/Common2.pas -> TBaseX@other/Common2.pas",
            "E contains Common@lib/Common.pas -> TBaseX@lib/Common.pas",
            "E contains Common@lib/Common.pas -> TMid@lib/Common.pas",
            "E contains Derived.dfm@app/Derived.dfm -> TDerived@app/Derived.dfm",
            "E contains Derived.pas@app/Derived.pas -> Derived@app/Derived.pas",
            "E contains Derived@app/Derived.pas -> Helper2()@app/Derived.pas",
            "E contains Derived@app/Derived.pas -> TD2@app/Derived.pas",
            "E contains Derived@app/Derived.pas -> TD3@app/Derived.pas",
            "E contains Derived@app/Derived.pas -> TDerived@app/Derived.pas",
            "E contains Inc1@app/inc1.inc -> TInc@app/inc1.inc",
            "E contains Pp1.pp@app/Pp1.pp -> pp1@app/Pp1.pp",
            "E contains inc1.inc@app/inc1.inc -> Inc1@app/inc1.inc",
            "E contains pp1@app/Pp1.pp -> TPp@app/Pp1.pp",
            "E imports App@app/App.lpr -> Common.pas@lib/Common.pas",
            "E imports App@app/App.lpr -> app_derived@",
            "E imports Derived@app/Derived.pas -> Common.pas@lib/Common.pas",
            "E imports Derived@app/Derived.pas -> classes@",
            "E imports pp1@app/Pp1.pp -> app_derived@",
            "E imports pp1@app/Pp1.pp -> sysutils@",
            "E inherits TBaseX@lib/Common.pas -> TObject@lib/Common.pas",
            "E inherits TBaseX@other/Common2.pas -> TObject@other/Common2.pas",
            "E inherits TD2@app/Derived.pas -> TList@app/Derived.pas",
            "E inherits TD3@app/Derived.pas -> TBaseX@app/Derived.pas",
            "E inherits TDerived@app/Derived.pas -> TMid@lib/Common.pas",
            "E inherits TMid@lib/Common.pas -> TBaseX@lib/Common.pas",
            "E method TBaseX@lib/Common.pas -> DoThing()@lib/Common.pas",
            "E method TBaseX@lib/Common.pas -> Shared()@lib/Common.pas",
            "E method TBaseX@other/Common2.pas -> DoThing()@other/Common2.pas",
            "E method TD3@app/Derived.pas -> Go3()@app/Derived.pas",
            "E method TDerived@app/Derived.pas -> Go()@app/Derived.pas",
            "E method TDerived@app/Derived.pas -> Go2()@app/Derived.pas",
            "E method TMid@lib/Common.pas -> MidOp()@lib/Common.pas",
            "E method TPp@app/Pp1.pp -> Q()@app/Pp1.pp",
            "E references Go()@app/Derived.dfm -> Go()@app/Derived.pas",
            "E references TDerived@app/Derived.dfm -> Go()@app/Derived.dfm",
            "E references TDerived@app/Derived.dfm -> Go3()@app/Derived.dfm",
            "E references TDerived@app/Derived.dfm -> TDerived@app/Derived.pas",
            "N App.lpr@app/App.lpr",
            "N App@app/App.lpr",
            "N Common.pas@lib/Common.pas",
            "N Common2.pas@other/Common2.pas",
            "N Common2@other/Common2.pas",
            "N Common@lib/Common.pas",
            "N Derived.dfm@app/Derived.dfm",
            "N Derived.pas@app/Derived.pas",
            "N Derived@app/Derived.pas",
            "N DoThing()@lib/Common.pas",
            "N DoThing()@other/Common2.pas",
            "N Go()@app/Derived.dfm",
            "N Go()@app/Derived.pas",
            "N Go2()@app/Derived.pas",
            "N Go3()@app/Derived.dfm",
            "N Go3()@app/Derived.pas",
            "N Helper2()@app/Derived.pas",
            "N Inc1@app/inc1.inc",
            "N MidOp()@lib/Common.pas",
            "N Pp1.pp@app/Pp1.pp",
            "N Q()@app/Pp1.pp",
            "N Shared()@lib/Common.pas",
            "N TBaseX@app/Derived.pas",
            "N TBaseX@lib/Common.pas",
            "N TBaseX@other/Common2.pas",
            "N TD2@app/Derived.pas",
            "N TD3@app/Derived.pas",
            "N TDerived@app/Derived.dfm",
            "N TDerived@app/Derived.pas",
            "N TInc@app/inc1.inc",
            "N TList@app/Derived.pas",
            "N TMid@app/Derived.pas",
            "N TMid@lib/Common.pas",
            "N TObject@lib/Common.pas",
            "N TObject@other/Common2.pas",
            "N TPp@app/Pp1.pp",
            "N app_derived@",
            "N classes@",
            "N inc1.inc@app/inc1.inc",
            "N pp1@app/Pp1.pp",
            "N sysutils@",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<BTreeSet<_>>()
    );
}

/// A program with a `uses` list, a unit with a generic class, a record, an interface and calls through `Self`, `inherited` and strings and comments, and a Lazarus form.
#[test]
fn test_program_units_and_interfaces() {
    let ext = run(&[
        (
            "Main.dpr",
            r#"program Main;
uses
  Forms, // comment uses Fake;
  Unit1 in 'src\Unit1.pas',
  XFormP in 'src/base/XFormP.pas',
  SysUtils;
{$R *.res}
begin
  Application.Initialize;
  Helper;
end.
"#,
        ),
        (
            "src/base/XFormP.pas",
            r#"unit XFormP;
interface
type
  TXForm = class(TObject)
  public
    procedure BaseOp; virtual;
    function Count: Integer;
  end;
  TList2<T> = class(TObject) end;
  TRec = packed record
    X: Integer;
  end;
  IFoo = interface(IUnknown)
    procedure Go;
  end;
implementation
procedure TXForm.BaseOp;
begin
  Count;
end;
function TXForm.Count: Integer;
begin
  Result := 0;
end;
initialization
  Foo;
end.
"#,
        ),
        (
            "src/Unit1.pas",
            r#"unit Unit1;
interface
uses XFormP, Classes, System.SysUtils;
type
  TForm1 = class(TXForm)
  private
    procedure Btn1Click(Sender: TObject);
  public
    procedure Run;
    procedure Missing(a: Integer; b: string); overload;
  end;
  TCls2 = class(TForm1, IFoo)
    procedure Run;
  end;
var
  Form1: TForm1;
implementation
{$R *.dfm}
uses Windows;
procedure TForm1.Btn1Click(Sender: TObject);
begin
  BaseOp;
  Self.Run;
  ShowMessage('x'); // call; Run;
  (* Count; *)
  Free;
end;
procedure TForm1.Run;
begin
  if True then begin
    Count();
  end;
  Helper;
  try
    Missing(1, 'x');
  finally
    DoIt
  end;
end;
procedure TForm1.Missing(a: Integer; b: string);
begin
end;
procedure Helper;
begin
  Run
end;
procedure TCls2.Run;
begin
  BaseOp;
end;
procedure Helper;
begin
end;
end.
"#,
        ),
        (
            "src/Unit1.dfm",
            r#"object Form1: TForm1
  Left = 0
  OnCreate = FormCreate
  object Btn1: TButton
    OnClick = Btn1Click
    object Sub: TPanel
    end
  end
  object Btn2: TButton
    OnClick = Missing
  end
  inherited Foo: TLabel
    OnClick = Nowhere
  end
end
"#,
        ),
        (
            "src/forms/Other.pas",
            r#"unit Other;
interface
type
  TOther = class
    procedure Foo;
  end;
implementation
procedure TOther.Foo; begin end;
end.
"#,
        ),
        (
            "src/forms/Other.lfm",
            r#"object Form1: TForm1
  Left = 0
  OnCreate = FormCreate
  object Btn1: TButton
    OnClick = Btn1Click
    object Sub: TPanel
    end
  end
  object Btn2: TButton
    OnClick = Missing
  end
  inherited Foo: TLabel
    OnClick = Nowhere
  end
end
"#,
        ),
    ]);
    assert_eq!(
        shape(&ext),
        [
            "E calls BaseOp()@src/base/XFormP.pas -> Count()@src/base/XFormP.pas",
            "E calls Btn1Click()@src/Unit1.pas -> BaseOp()@src/base/XFormP.pas",
            "E calls Btn1Click()@src/Unit1.pas -> Run()@src/Unit1.pas",
            "E calls Run()@src/Unit1.pas -> BaseOp()@src/base/XFormP.pas",
            "E calls Run()@src/Unit1.pas -> Count()@src/base/XFormP.pas",
            "E calls Run()@src/Unit1.pas -> Missing()@src/Unit1.pas",
            "E contains Main.dpr@Main.dpr -> Main@Main.dpr",
            "E contains Other.lfm@src/forms/Other.lfm -> TForm1@src/forms/Other.lfm",
            "E contains Other.pas@src/forms/Other.pas -> Other@src/forms/Other.pas",
            "E contains Other@src/forms/Other.pas -> TOther@src/forms/Other.pas",
            "E contains TButton@src/Unit1.dfm -> TPanel@src/Unit1.dfm",
            "E contains TButton@src/forms/Other.lfm -> TPanel@src/forms/Other.lfm",
            "E contains TForm1@src/Unit1.dfm -> TButton@src/Unit1.dfm",
            "E contains TForm1@src/Unit1.dfm -> TLabel@src/Unit1.dfm",
            "E contains TForm1@src/forms/Other.lfm -> TButton@src/forms/Other.lfm",
            "E contains TForm1@src/forms/Other.lfm -> TLabel@src/forms/Other.lfm",
            "E contains Unit1.dfm@src/Unit1.dfm -> TForm1@src/Unit1.dfm",
            "E contains Unit1.pas@src/Unit1.pas -> Unit1@src/Unit1.pas",
            "E contains Unit1@src/Unit1.pas -> Helper()@src/Unit1.pas",
            "E contains Unit1@src/Unit1.pas -> TCls2@src/Unit1.pas",
            "E contains Unit1@src/Unit1.pas -> TForm1@src/Unit1.pas",
            "E contains XFormP.pas@src/base/XFormP.pas -> XFormP@src/base/XFormP.pas",
            "E contains XFormP@src/base/XFormP.pas -> IFoo@src/base/XFormP.pas",
            "E contains XFormP@src/base/XFormP.pas -> TList2@src/base/XFormP.pas",
            "E contains XFormP@src/base/XFormP.pas -> TRec@src/base/XFormP.pas",
            "E contains XFormP@src/base/XFormP.pas -> TXForm@src/base/XFormP.pas",
            "E imports Main@Main.dpr -> XFormP.pas@src/base/XFormP.pas",
            "E imports Main@Main.dpr -> forms@",
            "E imports Main@Main.dpr -> src_unit1@",
            "E imports Main@Main.dpr -> sysutils@",
            "E imports Unit1@src/Unit1.pas -> XFormP.pas@src/base/XFormP.pas",
            "E imports Unit1@src/Unit1.pas -> classes@",
            "E imports Unit1@src/Unit1.pas -> system_sysutils@",
            "E imports Unit1@src/Unit1.pas -> windows@",
            "E inherits IFoo@src/base/XFormP.pas -> IUnknown@src/base/XFormP.pas",
            "E inherits TCls2@src/Unit1.pas -> IFoo@src/base/XFormP.pas",
            "E inherits TCls2@src/Unit1.pas -> TForm1@src/Unit1.pas",
            "E inherits TForm1@src/Unit1.pas -> TXForm@src/base/XFormP.pas",
            "E inherits TList2@src/base/XFormP.pas -> TObject@src/base/XFormP.pas",
            "E inherits TXForm@src/base/XFormP.pas -> TObject@src/base/XFormP.pas",
            "E method IFoo@src/base/XFormP.pas -> Go()@src/base/XFormP.pas",
            "E method TCls2@src/Unit1.pas -> Run()@src/Unit1.pas",
            "E method TForm1@src/Unit1.pas -> Btn1Click()@src/Unit1.pas",
            "E method TForm1@src/Unit1.pas -> Missing()@src/Unit1.pas",
            "E method TForm1@src/Unit1.pas -> Run()@src/Unit1.pas",
            "E method TOther@src/forms/Other.pas -> Foo()@src/forms/Other.pas",
            "E method TXForm@src/base/XFormP.pas -> BaseOp()@src/base/XFormP.pas",
            "E method TXForm@src/base/XFormP.pas -> Count()@src/base/XFormP.pas",
            "E references Btn1Click()@src/Unit1.dfm -> Btn1Click()@src/Unit1.pas",
            "E references Missing()@src/Unit1.dfm -> Missing()@src/Unit1.pas",
            "E references TButton@src/Unit1.dfm -> Btn1Click()@src/Unit1.dfm",
            "E references TButton@src/Unit1.dfm -> Missing()@src/Unit1.dfm",
            "E references TButton@src/forms/Other.lfm -> Btn1Click()@src/forms/Other.lfm",
            "E references TButton@src/forms/Other.lfm -> Missing()@src/forms/Other.lfm",
            "E references TForm1@src/Unit1.dfm -> FormCreate()@src/Unit1.dfm",
            "E references TForm1@src/Unit1.dfm -> TForm1@src/Unit1.pas",
            "E references TForm1@src/forms/Other.lfm -> FormCreate()@src/forms/Other.lfm",
            "E references TLabel@src/Unit1.dfm -> Nowhere()@src/Unit1.dfm",
            "E references TLabel@src/forms/Other.lfm -> Nowhere()@src/forms/Other.lfm",
            "N BaseOp()@src/base/XFormP.pas",
            "N Btn1Click()@src/Unit1.dfm",
            "N Btn1Click()@src/Unit1.pas",
            "N Btn1Click()@src/forms/Other.lfm",
            "N Count()@src/base/XFormP.pas",
            "N Foo()@src/forms/Other.pas",
            "N FormCreate()@src/Unit1.dfm",
            "N FormCreate()@src/forms/Other.lfm",
            "N Go()@src/base/XFormP.pas",
            "N Helper()@src/Unit1.pas",
            "N IFoo@src/Unit1.pas",
            "N IFoo@src/base/XFormP.pas",
            "N IUnknown@src/base/XFormP.pas",
            "N Main.dpr@Main.dpr",
            "N Main@Main.dpr",
            "N Missing()@src/Unit1.dfm",
            "N Missing()@src/Unit1.pas",
            "N Missing()@src/forms/Other.lfm",
            "N Nowhere()@src/Unit1.dfm",
            "N Nowhere()@src/forms/Other.lfm",
            "N Other.lfm@src/forms/Other.lfm",
            "N Other.pas@src/forms/Other.pas",
            "N Other@src/forms/Other.pas",
            "N Run()@src/Unit1.pas",
            "N Run()@src/Unit1.pas",
            "N TButton@src/Unit1.dfm",
            "N TButton@src/forms/Other.lfm",
            "N TCls2@src/Unit1.pas",
            "N TForm1@src/Unit1.dfm",
            "N TForm1@src/Unit1.pas",
            "N TForm1@src/forms/Other.lfm",
            "N TLabel@src/Unit1.dfm",
            "N TLabel@src/forms/Other.lfm",
            "N TList2@src/base/XFormP.pas",
            "N TObject@src/base/XFormP.pas",
            "N TOther@src/forms/Other.pas",
            "N TPanel@src/Unit1.dfm",
            "N TPanel@src/forms/Other.lfm",
            "N TRec@src/base/XFormP.pas",
            "N TXForm@src/Unit1.pas",
            "N TXForm@src/base/XFormP.pas",
            "N Unit1.dfm@src/Unit1.dfm",
            "N Unit1.pas@src/Unit1.pas",
            "N Unit1@src/Unit1.pas",
            "N XFormP.pas@src/base/XFormP.pas",
            "N XFormP@src/base/XFormP.pas",
            "N classes@",
            "N forms@",
            "N src_unit1@",
            "N system_sysutils@",
            "N sysutils@",
            "N windows@",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<BTreeSet<_>>()
    );
}

/// A `.dfm` that starts with the bytes `FF 0A` is a binary resource stream: no node, not even the
/// file's.
#[test]
fn test_binary_dfm_is_empty() {
    kinds::register_kinds();
    let r = file_from_bytes("a.dfm", b"\xff\x0aTPF0\x05TForm");
    assert!(r.nodes.is_empty() && r.edges.is_empty());
}

/// A no-break space is white space of two bytes: the list of names starts inside it.
#[test]
fn test_uses_of_a_wide_space() {
    kinds::register_kinds();
    let of = |space: &str| {
        let text = format!("unit U;\ninterface\nuses {space};\nimplementation\nend.\n");
        let r = file_from_bytes("U.pas", text.as_bytes());
        (r.nodes, r.pas)
    };
    for space in ["\u{a0}", "\u{2028}", " \u{3000}"] {
        assert_eq!(of(space), of("  "), "{space:?}");
    }
}

/// A form is read line by line (Python `str.splitlines`): `end` closes a block only alone on its
/// line, `inherited` and `inline` open one, a handler outside any object is not one, and an
/// object that repeats a class (a second `TButton`) is one node under each parent.
#[test]
fn test_form_blocks() {
    let ext = run(&[(
        "f.lfm",
        "OnTop = Outside\r\nobject A: TForm\r\n  object B: TButton\r\n    OnClick = H\r\n  end\r\n  object C: TButton\r\n    OnClick = H\r\n  end ; x\r\n  OnShow = S\r\nend\r\n",
    )]);
    assert_eq!(
        shape(&ext),
        [
            "N f.lfm@f.lfm",
            "N TForm@f.lfm",
            "N TButton@f.lfm",
            "N H()@f.lfm",
            "N S()@f.lfm",
            "E contains f.lfm@f.lfm -> TForm@f.lfm",
            "E contains TForm@f.lfm -> TButton@f.lfm",
            "E references TButton@f.lfm -> H()@f.lfm",
            "E references TButton@f.lfm -> S()@f.lfm",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<BTreeSet<_>>()
    );
}

/// Python `\w` and `\s` are Unicode (upstream, same files): a Cyrillic class, component and
/// handler name; a no-break space as indentation (`\s`), and `splitlines` still reads U+000C as a
/// line end.
#[test]
fn test_unicode_names_and_space() {
    let ext = run(&[
        (
            "forms/Uni.lfm",
            "object F: TФорма\n  object П: TButton\n    OnClick = Нажать\n  end\nend\n",
        ),
        (
            "forms/Nbsp.lfm",
            "object F: TF\n\u{a0} object G: TG\n\u{a0} end\n  OnClick = A\x0cOnClick = B\nend\n",
        ),
        (
            "sub/Uni.pas",
            "unit Uni;\ninterface\ntype\n  TКласс = class\n    procedure Проц;\n  end;\nimplementation\nend.\n",
        ),
    ]);
    let s = shape(&ext);
    for want in [
        "E contains TФорма@forms/Uni.lfm -> TButton@forms/Uni.lfm",
        "E references TButton@forms/Uni.lfm -> Нажать()@forms/Uni.lfm",
        "E contains TF@forms/Nbsp.lfm -> TG@forms/Nbsp.lfm",
        "E references TF@forms/Nbsp.lfm -> B()@forms/Nbsp.lfm",
        "E contains Uni@sub/Uni.pas -> TКласс@sub/Uni.pas",
    ] {
        assert!(s.contains(want), "{want} in {s:?}");
    }
    assert!(!s.iter().any(|l| l.contains("T@")), "{s:?}");
}

/// A Pascal file that is not UTF-8 is read as cp1252 (upstream `_read_source_bytes`), so `TCafž`
/// and the `TCafž.Run` it implements stay whole (`\x9e` is `ž` in cp1252, a control in latin-1).
#[test]
fn test_cp1252_source() {
    kinds::register_kinds();
    let src = b"unit Lat;\ninterface\ntype\n  TCaf\x9e = class\n    procedure Run;\n  end;\nimplementation\nprocedure TCaf\x9e.Run;\nbegin\nend;\nend.\n";
    let r = vec![file_from_bytes("sub/Lat.pas", src)];
    let ext = resolve(&r, &["sub/Lat.pas".to_string()], 1);
    let s = shape(&ext);
    for want in [
        "N TCafž@sub/Lat.pas",
        "N Run()@sub/Lat.pas",
        "E method TCafž@sub/Lat.pas -> Run()@sub/Lat.pas",
    ] {
        assert!(s.contains(want), "{want} in {s:?}");
    }
}

/// A form that is not UTF-8 has each bad byte replaced (Python `errors="replace"`), and U+FFFD
/// is not `\w`: `object B\xe9: TB\xe9x` is no component, as upstream.
#[test]
fn test_form_bad_bytes_replaced() {
    kinds::register_kinds();
    let r = file_from_bytes(
        "f.dfm",
        b"object F: TF\n  object B\xe9: TB\xe9x\n  end\n  OnClick = Cl\xe9ck\nend\n",
    );
    let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["f.dfm", "TF"]);
}

/// A `.lfm` is read as source text (upstream `_read_source_text`): cp1252 when it is not UTF-8,
/// and UTF-16 with a byte-order mark; only `.dfm` replaces bad bytes.
#[test]
fn test_lfm_decodes_as_source_text() {
    kinds::register_kinds();
    let r = file_from_bytes(
        "a/LatL.lfm",
        b"object B\xe9: TB\xe9x\n  OnClick = Cl\xe9ck\nend\n",
    );
    let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["LatL.lfm", "TB\u{e9}x", "Cl\u{e9}ck()"]);
    let mut u16le = vec![0xff, 0xfe];
    for c in "object G: TGee\n  OnClick = Go\nend\n".encode_utf16() {
        u16le.extend(c.to_le_bytes());
    }
    let r = file_from_bytes("a/U16.lfm", &u16le);
    let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["U16.lfm", "TGee", "Go()"]);
}

/// Python `\b` follows Unicode `\w`: `Übersicht` and `МойClass` are no `bersicht` and `Class`
/// (RE2 would see a boundary after the non-ASCII letter).
#[test]
fn test_word_boundary_is_unicode() {
    kinds::register_kinds();
    let src = "unit Ub;\ninterface\ntype\n  \u{dc}bersicht = class(TObject)\n    procedure Zeige;\n  end;\n  \u{41c}\u{43e}\u{439}Class = class\n  end;\nimplementation\nend.\n";
    let r = file_from_bytes("a/Ub.pas", src.as_bytes());
    let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["Ub.pas", "Ub"], "{labels:?}");
}

/// `(source label, target label, line)` of the edges of a relation in one file.
fn edges_of(r: &crate::extract::extract::Result, rel: &str) -> Vec<(String, String, String)> {
    let label = |id: &str| {
        let n = r.nodes.iter().find(|n| n.id.as_str() == id);
        n.map_or_else(String::new, |n| n.label.to_string())
    };
    r.edges
        .iter()
        .filter(|e| e.relation.to_string() == rel)
        .map(|e| {
            (
                label(e.source.as_str()),
                label(e.target.as_str()),
                e.source_location.to_string(),
            )
        })
        .collect()
}

fn pairs(r: &crate::extract::extract::Result, rel: &str) -> BTreeSet<String> {
    edges_of(r, rel)
        .iter()
        .map(|(s, t, _)| format!("{s}->{t}"))
        .collect()
}

fn set(want: &[&str]) -> BTreeSet<String> {
    want.iter().map(ToString::to_string).collect()
}

fn pas(src: &str) -> crate::extract::extract::Result {
    kinds::register_kinds();
    file_from_bytes("a/x.pas", src.as_bytes())
}

/// Upstream 0.9.133 `test_pascal_oneline_and_forward_class_do_not_swallow_next_class` (#873).
#[test]
fn test_oneline_and_forward_class() {
    let r = pas(
        "unit OneLine;\ninterface\nuses SysUtils;\ntype\n  TForward = class;\n  EWidgetError = class(Exception);\n  TWidget = class\n  public\n    procedure Paint;\n    function Size: Integer;\n  end;\n  TForward = class\n  public\n    procedure Go;\n  end;\nimplementation\nprocedure TWidget.Paint;\nbegin\nend;\nfunction TWidget.Size: Integer;\nbegin\n  Result := 0;\nend;\nprocedure TForward.Go;\nbegin\nend;\nend.\n",
    );
    assert_eq!(
        pairs(&r, "method"),
        set(&["TWidget->Paint()", "TWidget->Size()", "TForward->Go()"])
    );
    assert_eq!(
        pairs(&r, "contains"),
        set(&[
            "x.pas->OneLine",
            "OneLine->TForward",
            "OneLine->EWidgetError",
            "OneLine->TWidget"
        ])
    );
}

/// Upstream 0.9.133 `test_pascal_class_of_and_implementation_section_classes` (#873).
#[test]
fn test_class_of_and_implementation_classes() {
    let r = pas(
        "unit ClassOf;\ninterface\ntype\n  TBase = class\n  public\n    function Kind: Integer; virtual; abstract;\n  end;\n  TBaseClass = class of TBase;\n  TDerived = class(TBase)\n  public\n    function Kind: Integer; override;\n  end;\nimplementation\nfunction TDerived.Kind: Integer;\nbegin\n  Result := 1;\nend;\nend.\n",
    );
    assert_eq!(pairs(&r, "inherits"), set(&["TDerived->TBase"]));
    assert_eq!(
        pairs(&r, "method"),
        set(&["TBase->Kind()", "TDerived->Kind()"])
    );
    let r = pas(
        "unit ImplClass;\ninterface\nprocedure Run;\nimplementation\ntype\n  THelper = class\n  public\n    procedure Work;\n  end;\nprocedure THelper.Work;\nbegin\nend;\nprocedure Run;\nvar\n  H: THelper;\nbegin\n  H := THelper.Create;\n  H.Work;\n  H.Free;\nend;\nend.\n",
    );
    assert_eq!(pairs(&r, "method"), set(&["THelper->Work()"]));
    assert_eq!(
        pairs(&r, "contains"),
        set(&["x.pas->ImplClass", "ImplClass->THelper", "ImplClass->Run()"])
    );
}

/// Upstream 0.9.133 `test_pascal_regex_methods_after_nested_types` and
/// `test_pascal_regex_variant_record_does_not_end_outer_class`, and the `class sealed` and
/// `class abstract` of #873.
#[test]
fn test_methods_after_nested_types() {
    for (a, b) in [("", "implementation\n"), ("implementation\n", "")] {
        let r = pas(&format!(
            "unit Nested;\ninterface\n{a}type TOuter = class\n  type\n    TInner = record\n      Data: record X: Integer; end;\n    end;\n    TForward = class;\n    TRef = class of TForward;\n    THelper = class\n      procedure Hidden;\n    end;\n  const EndText = 'end;';\n  public\n    procedure Foo;\n  end;\n{b}end.\n"
        ));
        assert_eq!(pairs(&r, "method"), set(&["TOuter->Foo()"]));
        assert!(!r.nodes.iter().any(|n| n.label == "Hidden()"));
    }
    let r = pas(
        "unit Variant;\ninterface\ntype\n  TOuter = class\n  type\n    TInner = record X: Integer; end;\n    TCase = packed record\n      case B: Boolean of\n        True: (X: Integer);\n        False: (R: record Y: Byte; end);\n    end;\n  procedure Foo;\n  end;\nimplementation\nend.\n",
    );
    assert_eq!(pairs(&r, "method"), set(&["TOuter->Foo()"]));
    let r = pas(
        "unit S;\ninterface\ntype\n  TOuter = class sealed\n    &end: Integer;\n    procedure Q;\n  end;\n  TAbs = class abstract(TOuter)\n  end;\nimplementation\nend.\n",
    );
    assert_eq!(pairs(&r, "method"), set(&["TOuter->Q()"]));
    assert_eq!(pairs(&r, "inherits"), set(&["TAbs->TOuter"]));
}

/// Upstream 0.9.133 `test_pascal_regex_ignores_declarations_in_strings` and
/// `test_pascal_regex_stray_apostrophe_keeps_following_class` (#873).
#[test]
fn test_string_contents_are_blank() {
    for lit in [
        "'TFake = class'",
        "'it''s TFake = class'",
        "'{ TFake = class'",
        "'procedure TFake;'",
        "'end; TFake(1)'",
        "'\'\'\n  TFake = class\n  it's\n  '\'\'",
    ] {
        let src = format!(
            "unit Strings;\ninterface\nuses Helper in 'Helper.pas', SysUtils;\nimplementation\nprocedure Run;\nbegin\n  WriteLn({lit});\n  Later;\nend;\nprocedure Later;\nbegin\nend;\nend.\n"
        );
        let r = pas(&src);
        let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, ["x.pas", "Strings", "Run()", "Later()"], "{lit}");
        assert_eq!(pairs(&r, "calls"), set(&["Run()->Later()"]), "{lit}");
        assert_eq!(r.pas.len(), 2, "{lit} {:?}", r.pas);
        let at = src[..src.find("procedure Later").unwrap()]
            .matches('\n')
            .count()
            + 1;
        let later = edges_of(&r, "contains").pop().unwrap();
        assert_eq!((later.1.as_str(), later.2), ("Later()", format!("L{at}")));
    }
    for prefix in [
        "// don't break\n",
        "{ don't break }\n",
        "(* don't break *)\n",
        "{$MESSAGE 'don''t'}\n",
        "procedure Q; asm cmp al, \"'\" end;\n",
    ] {
        let r = pas(&format!(
            "unit Apostrophe;\ninterface\nimplementation\n{prefix}type\n  TReal = class\n    procedure Foo;\n  end;\nconst S = 'x';\nend.\n"
        ));
        assert_eq!(
            edges_of(&r, "method"),
            [("TReal".into(), "Foo()".into(), "L7".into())],
            "{prefix}"
        );
    }
}

/// Upstream runs past the end of these bodies: it takes `Helper` as a method and drops `TBaz`.
#[test]
fn test_a_type_body_ends_before_the_next_type() {
    for body in [
        "{$IFDEF FPC}\n  TFoo = class(TA)\n{$ELSE}\n  TFoo = class(TB)\n{$ENDIF}\n    procedure Bar;\n  end;",
        "TFoo = class(TA)\n    function Get<T: record>(const A: Integer): T;\n    procedure Bar;\n  end;",
        "TFoo = class(TA)\n    function Get<T: record, U>(const A: U): T;\n    procedure Bar;\n  end;",
        "TRec = record\n    x: Integer;\n  end align 16;\n  TFoo = class(TA)\n    procedure Bar;\n  end;",
        "TRec = record\n    x: Integer;\n  end deprecated 'use TNew';\n  TFoo = class(TA)\n    procedure Bar;\n  end platform deprecated;",
        // No known end: the next type is still read.
        "TRec = record\n    x: Integer;\n  end strange 1;\n  TFoo = class(TA)\n    procedure Bar;\n  end;",
    ] {
        let r = pas(&format!(
            "unit U;\ninterface\ntype\n  {body}\n  TBaz = class(TFoo)\n    procedure Qux;\n  end;\nprocedure Helper;\nimplementation\nprocedure Helper;\nbegin\nend;\nprocedure TFoo.Bar;\nbegin\nend;\nprocedure TBaz.Qux;\nbegin\nend;\nend.\n"
        ));
        let want = set(&["TFoo->Bar()", "TBaz->Qux()"]);
        assert_eq!(pairs(&r, "method"), want, "{body}");
        assert_eq!(pairs(&r, "inherits"), set(&["TBaz->TFoo"]), "{body}");
        assert!(pairs(&r, "contains").contains("U->Helper()"), "{body}");
    }
}

/// A header that runs past the word `implementation`, as in a file half written.
#[test]
fn test_a_type_header_ends_before_the_implementation() {
    for src in [
        "unit a;\ninterface\ntype\n  TFoo = class(\nimplementation\nfunction F(a: Integer): Boolean;\nbegin\nend;\nend.\n",
        "interface TFoo=class(implementation)x",
    ] {
        let r = file_from_bytes("a.pas", src.as_bytes());
        let found = |label: &str| r.nodes.iter().any(|n| n.label == label);
        assert!(found("a.pas") && found("TFoo"), "{src}");
        assert_eq!(found("F()"), src.contains("F("), "{src}");
    }
}

/// A call or a typecast in a default value does not end the header: `Low(Integer); Count: ..`.
#[test]
fn test_a_default_value_with_parentheses() {
    let r = pas("unit U;\ninterface\ntype\n  TFoo = class\n    \
         procedure Delete(Index: Integer = Low(Integer); Count: Integer = High(Integer));\n    \
         function Find(const S: string; Opt: TOpts = TOpts(0); N: Integer = 1): Boolean;\n  \
         end;\nimplementation\n\
         procedure Log(Level: Integer = Ord(llInfo); const Msg: string = '');\nbegin\nend;\n\
         procedure Each(procedure P(A: Integer); N: Integer);\nbegin\n  Log(1);\nend;\nend.\n");
    let methods = pairs(&r, "method");
    assert!(methods.contains("TFoo->Delete()") && methods.contains("TFoo->Find()"));
    assert!(pairs(&r, "calls").contains("Each()->Log()"));
}
