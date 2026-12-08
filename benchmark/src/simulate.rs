use std::env;
use std::f64::consts::PI;
use std::process;

/// Simulates a damped wave (e.g., a swinging pendulum slowing down)
/// over `steps` time intervals.
fn run_wave_simulation(steps: usize) {
    let frequency = 1.0; // 1 cycle per second
    let damping = 0.05; // Decay rate
    let dt = 0.1; // Time step (seconds)

    println!(
        "{:<8} | {:<10} | {:<10} | {:<10}",
        "Step", "Time (s)", "Position", "Velocity"
    );
    println!("{}", "-".repeat(46));

    for step in 0..steps {
        let t = step as f64 * dt;
        let omega = 2.0 * PI * frequency;
        let decay = (-damping * t).exp();

        // Position uses cosine, velocity uses sine
        let position = decay * (omega * t).cos();
        let velocity = -decay * omega * (omega * t).sin();

        println!(
            "{:<8} | {:<10.2} | {:<10.4} | {:<10.4}",
            step, t, position, velocity
        );
    }
}

fn main() {
    // Collect command-line arguments
    let args: Vec<String> = env::args().collect();

    // Ensure the user passed an argument
    if args.len() < 2 {
        eprintln!("Usage: {} <number_of_steps>", args[0]);
        process::exit(1);
    }

    // Parse the first argument into a positive integer (usize)
    let steps: usize = match args[1].parse() {
        Ok(num) => num,
        Err(_) => {
            eprintln!("Error: '{}' is not a valid positive integer.", args[1]);
            process::exit(1);
        }
    };

    run_wave_simulation(steps);
}
