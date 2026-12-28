//! Upstream `test_languages.py` Objective-C cases and the header/implementation fold and message
//! resolution of upstream `extract.py`, on the whole pipeline.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

/// `source relation target` by label, with ` [context]` for a reference.
fn edges(x: &Extraction) -> Vec<String> {
    let label = |id: &str| {
        x.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let mut s = format!(
                "{} {} {}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target)
            );
            if e.relation.as_str() == "references" {
                s = format!("{s} [{}]", e.context);
            }
            s
        })
        .collect();
    out.sort();
    out
}

fn want(x: &Extraction, present: &[&str]) {
    let got = edges(x);
    for w in present {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
}

fn labels<'x>(x: &'x Extraction, label: &str) -> Vec<&'x crate::model::Node> {
    x.nodes.iter().filter(|n| n.label == label).collect()
}

const HEADER: &str = r#"#import <Foundation/Foundation.h>
#import "Product.h"
NS_ASSUME_NONNULL_BEGIN
@protocol Speaker <NSObject>
- (void)speak;
@end
@interface Animal : NSObject <Speaker>
@property (nonatomic, strong) NSArray<Product *> *toys;
@property (nonatomic, strong) Product *favorite;
+ (instancetype)animalNamed:(NSString *)name;
- (void)feed:(Product *)p times:(int)n;
@end
typedef NS_ENUM(NSInteger, Mood) { MoodHappy, MoodSad };
typedef enum { Red, Green } Color;
NS_ASSUME_NONNULL_END
"#;

const IMPL: &str = r#"#import "Animal.h"
@import UIKit.UIView;
@implementation Animal {
    Product *_spare;
}
+ (instancetype)animalNamed:(NSString *)name { return [[Animal alloc] init]; }
- (void)feed:(Product *)p times:(int)n {
    [self speak];
    [self.favorite use];
    [_spare use];
    SEL s = @selector(speak);
    self.name;
}
- (void)speak {}
- (NSString *)name { return nil; }
@end
"#;

const PRODUCT: &str = "@interface Product : NSObject\n- (void)use;\n@end\n";
const PRODUCT_M: &str = "#import \"Product.h\"\n@implementation Product\n- (void)use {}\n@end\n";

#[test]
fn test_objc_header_and_implementation() {
    let x = run(&[
        ("Animal.h", HEADER),
        ("Animal.m", IMPL),
        ("Product.h", PRODUCT),
        ("Product.m", PRODUCT_M),
    ]);
    want(
        &x,
        &[
            "Animal.h contains Animal",
            "Animal.m contains Animal",
            "Animal.h contains <Speaker>",
            "<Speaker> method -speak",
            "Animal implements <Speaker>",
            "Animal inherits NSObject",
            "Animal references Product [field]",
            "Animal references NSArray [field]",
            "Animal method +animalNamed",
            "Animal method -feedtimes",
            "Animal method -name",
            "Animal.h contains Mood",
            "Mood case_of MoodSad",
            "Color case_of Green",
            "Animal.h imports Product.h",
            "Animal.m imports Animal.h",
            "+animalNamed references Animal [type]",
            "-feedtimes calls -speak",
            "-feedtimes accesses -name",
            "-feedtimes calls -use",
        ],
    );
    let got = edges(&x);
    // One class and one method of each selector for the pair.
    assert_eq!(labels(&x, "Animal").len(), 1, "{got:#?}");
    assert_eq!(labels(&x, "-feedtimes").len(), 1, "{got:#?}");
    let animal = labels(&x, "Animal")[0];
    assert_eq!(animal.source_file, "Animal.h");
    assert_eq!(animal.attributes.get("definition_file"), Some("Animal.m"));
    // `[self.favorite use]` and `[_spare use]` are one edge, typed by the property and the ivar.
    assert_eq!(
        got.iter().filter(|e| *e == "-feedtimes calls -use").count(),
        1,
        "{got:#?}"
    );
    assert!(x.edges.iter().all(|e| {
        e.relation.as_str() == "imports"
            || [&e.source, &e.target]
                .iter()
                .all(|id| x.nodes.iter().any(|n| n.id == **id))
    }));
}

#[test]
fn test_objc_receivers_and_categories() {
    let x = run(&[
        ("Product.h", PRODUCT),
        ("Product.m", PRODUCT_M),
        (
            "Product+Sale.h",
            "#import \"Product.h\"\n@interface Product (Sale)\n+ (void)sale;\n@end\n",
        ),
        (
            "Product+Sale.m",
            "@implementation Product (Sale)\n+ (void)sale {}\n@end\n",
        ),
        (
            "Shop.mm",
            "@implementation Shop\n- (void)open {\n    Product *p;\n    [p use];\n    [Product sale];\n    [Product missing];\n    [other use];\n}\n- (void)setup {}\n- (void)_setup {}\n@end\n",
        ),
    ]);
    want(
        &x,
        &[
            "-open calls -use",
            "-open calls +sale",
            "-open references Product [call]",
            "Shop method -setup",
            "Shop method -_setup",
        ],
    );
    assert_eq!(labels(&x, "Product").len(), 1, "{:#?}", edges(&x));
    assert_eq!(labels(&x, "+sale").len(), 1);
    let typed = x.edges.iter().find(|e| e.confidence_score == 0.85);
    assert!(typed.is_some(), "a typed local is INFERRED");
}

#[test]
fn test_objc_header_and_m_routing() {
    let nodes = |f: &str, s: &str| file_from_bytes(f, s.as_bytes()).nodes.len();
    // MATLAB.
    assert_eq!(nodes("f.m", "function y = f(x)\n% @x\ny = x;\nend\n"), 0);
    assert_eq!(nodes("f.mm", "int x;\n"), 1);
    // A header of enum macros only is ObjC, a C header stays C.
    let h =
        "typedef NS_OPTIONS(NSUInteger, Flag) {\n  FlagA = 1 << 0,\n} API_AVAILABLE(ios(13.0));\n";
    let r = file_from_bytes("flags.h", h.as_bytes());
    assert!(r.nodes.iter().any(|n| n.label == "FlagA"), "{:?}", r.nodes);
    assert!(file_from_bytes("c.h", b"struct s { int a; };\n").plain_c);
}
