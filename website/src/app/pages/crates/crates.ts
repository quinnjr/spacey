import { Component, signal } from '@angular/core';
import { CommonModule } from '@angular/common';
import { RouterModule } from '@angular/router';
import { FontAwesomeModule } from '@fortawesome/angular-fontawesome';
import {
  faGithub,
  faNpm,
  faRust
} from '@fortawesome/free-brands-svg-icons';
import {
  faArrowRight,
  faBars,
  faXmark,
  faCube,
  faCubes,
  faGear,
  faCode,
  faWandMagicSparkles,
  faTerminal,
  faDownload,
  faCopy,
  faCheck,
  faArrowUpRightFromSquare
} from '@fortawesome/free-solid-svg-icons';

interface Crate {
  name: string;
  description: string;
  longDescription: string;
  icon: any;
  color: string;
  features: string[];
  dependencies: string[];
  usage: string;
  cratesIoUrl: string;
  docsRsUrl: string;
}

@Component({
  selector: 'app-crates',
  standalone: true,
  imports: [CommonModule, RouterModule, FontAwesomeModule],
  templateUrl: './crates.html',
  styleUrl: './crates.css'
})
export class CratesComponent {
  // Icons
  faGithub = faGithub;
  faNpm = faNpm;
  faRust = faRust;
  faArrowRight = faArrowRight;
  faBars = faBars;
  faXmark = faXmark;
  faCube = faCube;
  faCubes = faCubes;
  faGear = faGear;
  faCode = faCode;
  faWandMagicSparkles = faWandMagicSparkles;
  faTerminal = faTerminal;
  faDownload = faDownload;
  faCopy = faCopy;
  faCheck = faCheck;
  faArrowUpRightFromSquare = faArrowUpRightFromSquare;

  mobileMenuOpen = signal(false);
  copiedCrate = signal<string | null>(null);

  crates: Crate[] = [
    {
      name: 'spacey',
      description: 'JavaScript engine and REPL',
      longDescription: 'The main entry point for Spacey. Provides a command-line REPL for interactive JavaScript/TypeScript execution and serves as the reference implementation for the engine.',
      icon: this.faTerminal,
      color: '#ff7139',
      features: [
        'Interactive REPL with syntax highlighting',
        'Command history and completion',
        'Execute .js and .ts files directly',
        'Colorful error messages'
      ],
      dependencies: ['spacey-satellite'],
      usage: `cargo install spacey

# Run the REPL
spacey

# Execute a file
spacey run script.js`,
      cratesIoUrl: 'https://crates.io/crates/spacey',
      docsRsUrl: 'https://docs.rs/spacey'
    },
    {
      name: 'spacey-satellite',
      description: 'Core JavaScript engine and Satellite integration',
      longDescription: 'The heart of Spacey. A complete JavaScript engine written in pure Rust, inspired by Mozilla\'s SpiderMonkey. Includes lexer, parser, compiler, and virtual machine, plus the bindings module that Satellite\'s WebIDL bindings sit on.',
      icon: this.faGear,
      color: '#9059ff',
      features: [
        'Full ES3 specification compliance',
        'Native TypeScript parsing',
        'Bytecode compiler & VM',
        'Precise mark-and-sweep garbage collector',
        'Satellite WebIDL binding layer (spacey_satellite::bindings)'
      ],
      dependencies: [],
      usage: `use spacey_satellite::Engine;

fn main() {
    let mut engine = Engine::new();

    match engine.eval("1 + 2 * 3") {
        Ok(result) => println!("Result: {}", result),
        Err(e) => eprintln!("Error: {}", e),
    }
}`,
      cratesIoUrl: 'https://crates.io/crates/spacey-satellite',
      docsRsUrl: 'https://docs.rs/spacey-satellite'
    },
    {
      name: 'spacey-macros',
      description: 'Developer-friendly utility macros',
      longDescription: 'A collection of macros that enhance the developer experience when working with Spacey. Includes timing utilities, error handling, collections, and more.',
      icon: this.faWandMagicSparkles,
      color: '#10b981',
      features: [
        'js_object! - Create JS objects easily',
        'js_array! - Create JS arrays',
        'time_it! - Performance measurement',
        'defer! - Go-style defer statements',
        'int_enum! - Integer enums with conversion'
      ],
      dependencies: [],
      usage: `use spacey_macros::{js_object, time_it, defer};

// Create a JS object
let obj = js_object! {
    "name" => "Spacey",
    "version" => 1
};

// Measure execution time
time_it!("parsing", {
    parser.parse(source)?;
});

// Defer cleanup
defer!(println!("cleanup"));`,
      cratesIoUrl: 'https://crates.io/crates/spacey-macros',
      docsRsUrl: 'https://docs.rs/spacey-macros'
    }
  ];

  // Stars for background animation
  stars = Array.from({ length: 50 }, (_, i) => ({
    id: i,
    x: Math.random() * 100,
    y: Math.random() * 100,
    delay: Math.random() * 3,
    opacity: 0.3 + Math.random() * 0.5
  }));

  toggleMobileMenu() {
    this.mobileMenuOpen.update(v => !v);
  }

  copyInstall(crateName: string) {
    const command = `cargo add ${crateName}`;

    navigator.clipboard.writeText(command);
    this.copiedCrate.set(crateName);

    setTimeout(() => {
      this.copiedCrate.set(null);
    }, 2000);
  }

  copyCode(code: string) {
    navigator.clipboard.writeText(code);
  }
}
